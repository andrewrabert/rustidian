//! All 9 Discovery & OAuth 2.1 endpoints:
//! 1. `GET /.well-known/oauth-protected-resource`
//! 2. `GET /.well-known/oauth-protected-resource/mcp`
//! 3. `GET /.well-known/oauth-authorization-server`
//! 4. `GET /.well-known/jwks.json`
//! 5. `POST /oauth/register` (RFC 7591 DCR)
//! 6. `GET /oauth/authorize`
//! 7. `POST /oauth/authorize`
//! 8. `POST /oauth/token`
//! 9. `POST /oauth/revoke` (RFC 7009)

use crate::{
    auth::{
        AuthRevocationEvent, ResourceKind, hash_password, random_token, sha256_hex_str,
        verify_password, verify_pkce_s256,
    },
    config::is_loopback_hostname,
    error::{ApiError, ApiResult, OAuthApiError},
    state::AppState,
    store::{AuthCodeRecord, OAuthClientRecord, OAuthConsentRecord, RefreshTokenRecord},
};
use axum::{
    Json,
    extract::{Form, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
};
use base64::Engine as _;
use chrono::{Duration, Utc};
use rustidian_protocol::{
    AuditOutcome, AuthMode, AuthorizationServerMetadata, DcrRequest, DcrResponse, JwksDocument,
    OAuthClientKind, OAuthScope, PermissionRevokedReason, ProtectedResourceMetadata, TokenResponse,
};
use serde::Deserialize;
use std::{collections::BTreeMap, str::FromStr, sync::Arc};
use url::Url;
use uuid::Uuid;

const MCP_MINIMAL_SCOPES: &[OAuthScope] = &[
    OAuthScope::VaultsRead,
    OAuthScope::NotesRead,
    OAuthScope::NotesWrite,
    OAuthScope::NotesDelete,
    OAuthScope::RecoveryRead,
    OAuthScope::RecoveryWrite,
    OAuthScope::OfflineAccess,
];

fn authorization_servers_for(state: &AppState) -> Vec<String> {
    match state.config.auth_mode {
        AuthMode::OAuth2Embedded => vec![state.config.effective_base_url()],
        AuthMode::OAuth2External => state
            .config
            .external_idp_issuer
            .clone()
            .into_iter()
            .collect(),
        AuthMode::None => Vec::new(),
    }
}

pub async fn protected_resource_v1(
    State(state): State<Arc<AppState>>,
) -> ApiResult<Json<ProtectedResourceMetadata>> {
    state.auth.require_auth_enabled()?;
    let base = state.config.effective_base_url();
    Ok(Json(ProtectedResourceMetadata {
        resource: ResourceKind::ApiV1.resource_uri(&base),
        authorization_servers: authorization_servers_for(&state),
        jwks_uri: (state.config.auth_mode == AuthMode::OAuth2Embedded)
            .then(|| format!("{base}/.well-known/jwks.json")),
        scopes_supported: OAuthScope::ALL.to_vec(),
        bearer_methods_supported: vec!["header".into()],
        resource_documentation: None,
    }))
}

pub async fn protected_resource_mcp(
    State(state): State<Arc<AppState>>,
) -> ApiResult<Json<ProtectedResourceMetadata>> {
    state.auth.require_auth_enabled()?;
    let base = state.config.effective_base_url();
    Ok(Json(ProtectedResourceMetadata {
        resource: ResourceKind::Mcp.resource_uri(&base),
        authorization_servers: authorization_servers_for(&state),
        jwks_uri: (state.config.auth_mode == AuthMode::OAuth2Embedded)
            .then(|| format!("{base}/.well-known/jwks.json")),
        scopes_supported: MCP_MINIMAL_SCOPES.to_vec(),
        bearer_methods_supported: vec!["header".into()],
        resource_documentation: Some(format!("{base}/docs/mcp")),
    }))
}

pub async fn authorization_server_metadata(
    State(state): State<Arc<AppState>>,
) -> ApiResult<Json<AuthorizationServerMetadata>> {
    state.auth.require_embedded_oauth()?;
    let base = state.config.effective_base_url();
    Ok(Json(AuthorizationServerMetadata {
        issuer: base.clone(),
        authorization_endpoint: format!("{base}/oauth/authorize"),
        token_endpoint: format!("{base}/oauth/token"),
        registration_endpoint: Some(format!("{base}/oauth/register")),
        revocation_endpoint: Some(format!("{base}/oauth/revoke")),
        jwks_uri: Some(format!("{base}/.well-known/jwks.json")),
        response_types_supported: vec!["code".into()],
        grant_types_supported: vec!["authorization_code".into(), "refresh_token".into()],
        token_endpoint_auth_methods_supported: vec![
            "none".into(),
            "client_secret_post".into(),
            "client_secret_basic".into(),
        ],
        code_challenge_methods_supported: vec!["S256".into()],
        scopes_supported: OAuthScope::ALL.to_vec(),
        client_id_metadata_document_supported: Some(true),
        resource_indicators_supported: Some(true),
    }))
}

pub async fn jwks(State(state): State<Arc<AppState>>) -> ApiResult<Json<JwksDocument>> {
    state.auth.require_embedded_oauth()?;
    Ok(Json(state.auth.jwks()))
}

/// Strict redirect URI validation per RFC 7591 + RFC 8252 + AUTH_AND_MCP.md §3.4.
fn validate_redirect_uri(raw: &str) -> Result<(), String> {
    if raw.contains('#') || raw.contains('*') {
        return Err(format!(
            "redirect_uri '{raw}' must not contain fragments or wildcards"
        ));
    }
    let parsed = Url::parse(raw).map_err(|e| format!("invalid redirect_uri '{raw}': {e}"))?;
    match parsed.scheme() {
        "https" => {
            if parsed.host_str().is_none() {
                return Err("https redirect_uri must have a host".into());
            }
            Ok(())
        }
        "http" => {
            let host = parsed.host_str().unwrap_or_default();
            if is_loopback_hostname(host) {
                Ok(())
            } else {
                Err(format!(
                    "non-loopback http redirect_uri '{raw}' is forbidden; use https://"
                ))
            }
        }
        "rustidian" => {
            if parsed.host_str() == Some("oauth") && parsed.path() == "/callback" {
                Ok(())
            } else {
                Err(format!(
                    "unsupported custom redirect_uri '{raw}'; expected rustidian://oauth/callback"
                ))
            }
        }
        other => Err(format!("unsupported redirect_uri scheme '{other}'")),
    }
}

pub async fn register_client(
    State(state): State<Arc<AppState>>,
    Json(req): Json<DcrRequest>,
) -> Response {
    if let Err(err) = state.auth.require_embedded_oauth() {
        return err.into_response();
    }
    if req.redirect_uris.is_empty() {
        return OAuthApiError::invalid_request("redirect_uris must contain at least one URI")
            .into_response();
    }
    for uri in &req.redirect_uris {
        if let Err(msg) = validate_redirect_uri(uri) {
            return OAuthApiError::invalid_request(msg).into_response();
        }
    }

    let auth_method = req
        .token_endpoint_auth_method
        .clone()
        .unwrap_or_else(|| "none".into());
    if !matches!(
        auth_method.as_str(),
        "none" | "client_secret_post" | "client_secret_basic"
    ) {
        return OAuthApiError::invalid_request(
            "token_endpoint_auth_method must be none, client_secret_post, or client_secret_basic",
        )
        .into_response();
    }

    let client_id = format!("dcr_{}", Uuid::new_v4().simple());
    let (client_secret, client_secret_hash) = if auth_method == "none" {
        (None, None)
    } else {
        let sec = random_token(32);
        let hashed = match hash_password(&sec) {
            Ok(h) => h,
            Err(e) => return ApiError::internal(e).into_response(),
        };
        (Some(sec), Some(hashed))
    };

    let now = Utc::now();
    let rec = OAuthClientRecord {
        client_id: client_id.clone(),
        client_name: req
            .client_name
            .clone()
            .unwrap_or_else(|| "OAuth Client".into()),
        kind: OAuthClientKind::Dcr,
        redirect_uris: req.redirect_uris.clone(),
        grant_types: if req.grant_types.is_empty() {
            vec!["authorization_code".into(), "refresh_token".into()]
        } else {
            req.grant_types.clone()
        },
        response_types: if req.response_types.is_empty() {
            vec!["code".into()]
        } else {
            req.response_types.clone()
        },
        token_endpoint_auth_method: auth_method,
        client_secret_hash,
        scope: req.scope.clone(),
        client_uri: req.client_uri.clone(),
        software_id: req.software_id.clone(),
        software_version: req.software_version.clone(),
        created_at: now,
        last_used_at: None,
        revoked: false,
    };

    if let Err(err) = state.store.put_oauth_client(&rec) {
        return err.into_response();
    }

    let resp = DcrResponse {
        request: req,
        client_id,
        client_secret,
        client_id_issued_at: now.timestamp(),
        client_secret_expires_at: None,
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    (StatusCode::CREATED, headers, Json(resp)).into_response()
}

#[derive(Deserialize)]
pub struct AuthorizeQuery {
    pub response_type: String,
    pub client_id: String,
    pub redirect_uri: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    pub code_challenge: String,
    pub code_challenge_method: String,
    #[serde(default)]
    pub resource: Option<String>,
}

#[derive(Deserialize)]
pub struct AuthorizePostForm {
    pub response_type: String,
    pub client_id: String,
    pub redirect_uri: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    pub code_challenge: String,
    pub code_challenge_method: String,
    #[serde(default)]
    pub resource: Option<String>,
    pub csrf_token: String,
    pub username: String,
    pub password: String,
    #[serde(default = "default_approve")]
    pub approve: String,
}

fn default_approve() -> String {
    "true".into()
}

fn authorize_security_headers() -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'none'"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h
}

#[allow(clippy::too_many_arguments)]
fn validate_authorize_client_and_pkce(
    state: &AppState,
    response_type: &str,
    client_id: &str,
    redirect_uri: &str,
    code_challenge: &str,
    code_challenge_method: &str,
    scope: Option<&str>,
    resource: Option<&str>,
) -> Result<(OAuthClientRecord, Vec<OAuthScope>, String), OAuthApiError> {
    if response_type != "code" {
        return Err(OAuthApiError::invalid_request(
            "Only response_type=code is supported (OAuth 2.1).",
        ));
    }
    if code_challenge_method != "S256" {
        return Err(OAuthApiError::invalid_request(
            "PKCE code_challenge_method=S256 is mandatory; 'plain' is rejected.",
        ));
    }
    if code_challenge.len() < 43 || code_challenge.len() > 128 {
        return Err(OAuthApiError::invalid_request(
            "Invalid PKCE code_challenge.",
        ));
    }
    let client = state
        .store
        .get_oauth_client(client_id)
        .map_err(|_| OAuthApiError::invalid_client("Client lookup error"))?
        .filter(|c| !c.revoked)
        .ok_or_else(|| OAuthApiError::invalid_client("Unknown or revoked client_id."))?;

    if !client.redirect_uris.iter().any(|u| u == redirect_uri) {
        return Err(OAuthApiError::invalid_request(
            "redirect_uri does not match registered client.",
        ));
    }

    let scopes = parse_scopes(scope)?;
    let base = state.config.effective_base_url();
    let res = match resource.filter(|r| !r.is_empty()) {
        Some(r) => {
            let v1 = ResourceKind::ApiV1.resource_uri(&base);
            let mcp = ResourceKind::Mcp.resource_uri(&base);
            let norm = r.trim_end_matches('/');
            if norm != v1 && norm != mcp {
                return Err(OAuthApiError::invalid_target(format!(
                    "Unsupported RFC 8707 resource '{r}'; expected '{v1}' or '{mcp}'."
                )));
            }
            norm.to_owned()
        }
        None => ResourceKind::ApiV1.resource_uri(&base),
    };

    Ok((client, scopes, res))
}

fn parse_scopes(raw: Option<&str>) -> Result<Vec<OAuthScope>, OAuthApiError> {
    let Some(s) = raw.filter(|s| !s.trim().is_empty()) else {
        return Ok(vec![OAuthScope::VaultsRead, OAuthScope::NotesRead]);
    };
    let mut out = Vec::new();
    for tok in s.split_whitespace() {
        let sc = OAuthScope::from_str(tok)
            .map_err(|_| OAuthApiError::invalid_scope(format!("Unknown scope '{tok}'")))?;
        if !out.contains(&sc) {
            out.push(sc);
        }
    }
    Ok(out)
}

pub async fn authorize_get(
    State(state): State<Arc<AppState>>,
    Query(q): Query<AuthorizeQuery>,
) -> Response {
    if let Err(err) = state.auth.require_embedded_oauth() {
        return err.into_response();
    }
    let (client, scopes, resource) = match validate_authorize_client_and_pkce(
        &state,
        &q.response_type,
        &q.client_id,
        &q.redirect_uri,
        &q.code_challenge,
        &q.code_challenge_method,
        q.scope.as_deref(),
        q.resource.as_deref(),
    ) {
        Ok(v) => v,
        Err(e) => return (authorize_security_headers(), e).into_response(),
    };

    let csrf = state.auth.issue_csrf_token();
    let scope_str = scopes
        .iter()
        .map(|s| s.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let state_val = q.state.unwrap_or_default();
    let html = format!(
        r#"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>Authorize {client_name}</title></head>
<body>
<h1>Authorize {client_name}</h1>
<p>Resource: <code>{resource}</code></p>
<p>Requested scopes: <code>{scope_str}</code></p>
<form method="POST" action="/oauth/authorize">
<input type="hidden" name="response_type" value="code"/>
<input type="hidden" name="client_id" value="{client_id}"/>
<input type="hidden" name="redirect_uri" value="{redirect_uri}"/>
<input type="hidden" name="scope" value="{scope_str}"/>
<input type="hidden" name="state" value="{state_val}"/>
<input type="hidden" name="code_challenge" value="{challenge}"/>
<input type="hidden" name="code_challenge_method" value="S256"/>
<input type="hidden" name="resource" value="{resource}"/>
<input type="hidden" name="csrf_token" value="{csrf}"/>
<input type="hidden" name="approve" value="true"/>
<label>Username <input name="username" required/></label>
<label>Password <input name="password" type="password" required/></label>
<button type="submit">Approve</button>
</form>
</body></html>"#,
        client_name = escape_html(&client.client_name),
        resource = escape_html(&resource),
        scope_str = escape_html(&scope_str),
        client_id = escape_html(&q.client_id),
        redirect_uri = escape_html(&q.redirect_uri),
        state_val = escape_html(&state_val),
        challenge = escape_html(&q.code_challenge),
        csrf = escape_html(&csrf),
    );
    (StatusCode::OK, authorize_security_headers(), Html(html)).into_response()
}

pub async fn authorize_post(
    State(state): State<Arc<AppState>>,
    Form(form): Form<AuthorizePostForm>,
) -> Response {
    if let Err(err) = state.auth.require_embedded_oauth() {
        return err.into_response();
    }
    let headers = authorize_security_headers();
    if !state.auth.consume_csrf_token(&form.csrf_token) {
        return (
            headers,
            OAuthApiError::invalid_request("Invalid or expired CSRF token."),
        )
            .into_response();
    }

    let (client, scopes, resource) = match validate_authorize_client_and_pkce(
        &state,
        &form.response_type,
        &form.client_id,
        &form.redirect_uri,
        &form.code_challenge,
        &form.code_challenge_method,
        form.scope.as_deref(),
        form.resource.as_deref(),
    ) {
        Ok(v) => v,
        Err(e) => return (headers, e).into_response(),
    };

    if form.approve != "true" {
        let mut url = Url::parse(&form.redirect_uri).unwrap();
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("error", "access_denied");
            if let Some(st) = form.state.as_deref().filter(|s| !s.is_empty()) {
                qp.append_pair("state", st);
            }
        }
        return (headers, Redirect::to(url.as_str())).into_response();
    }

    // Authenticate resource owner credentials (Argon2id).
    let user = match state.store.find_user_by_username(&form.username) {
        Ok(Some(u)) if !u.disabled => u,
        _ => {
            return (
                headers,
                OAuthApiError::new(
                    StatusCode::UNAUTHORIZED,
                    rustidian_protocol::OAuthErrorCode::AccessDenied,
                    "Invalid username or password.",
                ),
            )
                .into_response();
        }
    };
    let valid_pw = user
        .password_hash
        .as_deref()
        .is_some_and(|h| verify_password(&form.password, h));
    if !valid_pw {
        return (
            headers,
            OAuthApiError::new(
                StatusCode::UNAUTHORIZED,
                rustidian_protocol::OAuthErrorCode::AccessDenied,
                "Invalid username or password.",
            ),
        )
            .into_response();
    }

    // Record user consent & issue single-use 60-second authorization code.
    let now = Utc::now();
    let consent = OAuthConsentRecord {
        user_id: user.id.clone(),
        client_id: client.client_id.clone(),
        client_name: client.client_name.clone(),
        client_kind: client.kind,
        scopes: scopes.clone(),
        resources: vec![resource.clone()],
        granted_at: now,
        last_used_at: Some(now),
    };
    let _ = state.store.put_oauth_consent(&consent);

    let code = random_token(32);
    let code_hash = sha256_hex_str(&code);
    let rec = AuthCodeRecord {
        code_hash,
        client_id: client.client_id,
        user_id: user.id.clone(),
        redirect_uri: form.redirect_uri.clone(),
        scopes,
        resource,
        code_challenge: form.code_challenge,
        created_at: now,
        expires_at: now + Duration::seconds(60),
        used: false,
        issued_family_id: None,
        issued_session_id: None,
    };
    if let Err(e) = state.store.put_auth_code(&rec) {
        return (headers, e).into_response();
    }

    let mut redirect = Url::parse(&form.redirect_uri).unwrap();
    {
        let mut qp = redirect.query_pairs_mut();
        qp.append_pair("code", &code);
        if let Some(st) = form.state.as_deref().filter(|s| !s.is_empty()) {
            qp.append_pair("state", st);
        }
    }
    (headers, Redirect::to(redirect.as_str())).into_response()
}

#[derive(Deserialize)]
pub struct TokenForm {
    pub grant_type: String,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub code_verifier: Option<String>,
    #[serde(default)]
    pub redirect_uri: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub resource: Option<String>,
}

fn extract_basic_client_creds(headers: &HeaderMap) -> Option<(String, String)> {
    let raw = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())?;
    let b64 = raw.strip_prefix("Basic ")?;
    let decoded = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let (id, sec) = text.split_once(':')?;
    Some((id.to_owned(), sec.to_owned()))
}

fn verify_client_auth(
    state: &AppState,
    headers: &HeaderMap,
    form_client_id: Option<&str>,
    form_client_secret: Option<&str>,
) -> Result<OAuthClientRecord, OAuthApiError> {
    let basic = extract_basic_client_creds(headers);
    let client_id = basic
        .as_ref()
        .map(|(id, _)| id.as_str())
        .or(form_client_id)
        .ok_or_else(|| OAuthApiError::invalid_client("Missing client_id."))?;
    let client = state
        .store
        .get_oauth_client(client_id)
        .map_err(|_| OAuthApiError::invalid_client("Client lookup failed"))?
        .filter(|c| !c.revoked)
        .ok_or_else(|| OAuthApiError::invalid_client("Unknown or revoked client_id."))?;

    match client.token_endpoint_auth_method.as_str() {
        "none" => Ok(client),
        "client_secret_basic" | "client_secret_post" => {
            let provided = basic
                .as_ref()
                .map(|(_, s)| s.as_str())
                .or(form_client_secret)
                .ok_or_else(|| OAuthApiError::invalid_client("Missing client_secret."))?;
            let valid = client
                .client_secret_hash
                .as_deref()
                .is_some_and(|h| verify_password(provided, h));
            if !valid {
                return Err(OAuthApiError::invalid_client("Invalid client_secret."));
            }
            Ok(client)
        }
        _ => Err(OAuthApiError::invalid_client(
            "Unsupported client auth method.",
        )),
    }
}

pub async fn token_endpoint(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<TokenForm>,
) -> Response {
    if let Err(err) = state.auth.require_embedded_oauth() {
        return err.into_response();
    }
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp_headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));

    match form.grant_type.as_str() {
        "authorization_code" => {
            let client = match verify_client_auth(
                &state,
                &headers,
                form.client_id.as_deref(),
                form.client_secret.as_deref(),
            ) {
                Ok(c) => c,
                Err(e) => return e.into_response(),
            };
            let Some(code) = form.code.as_deref() else {
                return OAuthApiError::invalid_request("Missing authorization code.")
                    .into_response();
            };
            let Some(verifier) = form.code_verifier.as_deref() else {
                return OAuthApiError::invalid_request("Missing PKCE code_verifier.")
                    .into_response();
            };
            let Some(redirect_uri) = form.redirect_uri.as_deref() else {
                return OAuthApiError::invalid_request("Missing redirect_uri.").into_response();
            };

            let code_hash = sha256_hex_str(code);
            let mut rec = match state.store.get_auth_code(&code_hash) {
                Ok(Some(r)) => r,
                _ => {
                    return OAuthApiError::invalid_grant("Invalid authorization code.")
                        .into_response();
                }
            };

            // Single-use replay detection: revokes all tokens/sessions previously issued from this code!
            if rec.used {
                if let Some(fam) = rec.issued_family_id.as_deref() {
                    let _ = state.store.revoke_refresh_family(fam);
                }
                if let Some(sid) = rec.issued_session_id.as_deref() {
                    if let Ok(Some(mut sess)) = state.store.get_session(sid) {
                        sess.revoked = true;
                        let _ = state.store.put_session(&sess);
                    }
                    state
                        .auth
                        .broadcast_revocation(AuthRevocationEvent::SessionRevoked {
                            session_id: sid.to_owned(),
                            reason: PermissionRevokedReason::SessionRevoked,
                            detail: "Authorization code replay detected.".into(),
                        });
                }
                state.auth.record_audit(
                    None,
                    "oauth.auth_code_replay_detected",
                    AuditOutcome::Denied,
                    None,
                    Some(client.client_id),
                    BTreeMap::new(),
                );
                return OAuthApiError::invalid_grant("Authorization code already used.")
                    .into_response();
            }

            if rec.expires_at <= Utc::now() {
                return OAuthApiError::invalid_grant("Authorization code expired.").into_response();
            }
            if rec.client_id != client.client_id || rec.redirect_uri != redirect_uri {
                return OAuthApiError::invalid_grant("Authorization code binding mismatch.")
                    .into_response();
            }
            if !verify_pkce_s256(verifier, &rec.code_challenge) {
                return OAuthApiError::invalid_grant("PKCE code_verifier mismatch.")
                    .into_response();
            }
            if let Some(req_res) = form.resource.as_deref().filter(|r| !r.is_empty())
                && req_res.trim_end_matches('/') != rec.resource.trim_end_matches('/')
            {
                return OAuthApiError::invalid_target("Resource indicator mismatch.")
                    .into_response();
            }

            // Ensure user is still active.
            let Ok(Some(mut user)) = state.store.get_user(&rec.user_id) else {
                return OAuthApiError::invalid_grant("User no longer exists.").into_response();
            };
            if user.disabled {
                return OAuthApiError::invalid_grant("User account is disabled.").into_response();
            }

            let now = Utc::now();
            user.last_login_at = Some(now);
            let _ = state.store.put_user(&user);

            let session = match state.auth.create_session(
                &user.id,
                Some(client.client_id.clone()),
                Some(client.client_name.clone()),
                None,
                headers
                    .get(header::USER_AGENT)
                    .and_then(|v| v.to_str().ok())
                    .map(ToOwned::to_owned),
            ) {
                Ok(s) => s,
                Err(e) => return e.into_response(),
            };

            let (access_token, expires_in) = match state.auth.issue_access_token(
                &user.id,
                &rec.scopes,
                &rec.resource,
                Some(&session.id),
                Some(&client.client_id),
            ) {
                Ok(pair) => pair,
                Err(e) => return e.into_response(),
            };

            let family_id = format!("fam_{}", Uuid::new_v4().simple());
            let refresh_token = if rec.scopes.contains(&OAuthScope::OfflineAccess) {
                let raw_rt = random_token(32);
                let rt_rec = RefreshTokenRecord {
                    token_hash: sha256_hex_str(&raw_rt),
                    family_id: family_id.clone(),
                    session_id: session.id.clone(),
                    user_id: user.id.clone(),
                    client_id: client.client_id.clone(),
                    scopes: rec.scopes.clone(),
                    resource: rec.resource.clone(),
                    rotated: false,
                    revoked: false,
                    created_at: now,
                    expires_at: now + Duration::days(state.config.refresh_token_ttl_days),
                    absolute_expires_at: now
                        + Duration::days(state.config.refresh_token_abs_ttl_days),
                };
                if let Err(e) = state.store.put_refresh_token(&rt_rec) {
                    return e.into_response();
                }
                Some(raw_rt)
            } else {
                None
            };

            rec.used = true;
            rec.issued_family_id = Some(family_id);
            rec.issued_session_id = Some(session.id);
            let _ = state.store.put_auth_code(&rec);

            let scope_str = rec
                .scopes
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(" ");

            (
                StatusCode::OK,
                resp_headers,
                Json(TokenResponse {
                    access_token,
                    token_type: "Bearer".into(),
                    expires_in,
                    refresh_token,
                    scope: scope_str,
                }),
            )
                .into_response()
        }
        "refresh_token" => {
            let Some(raw_rt) = form.refresh_token.as_deref() else {
                return OAuthApiError::invalid_request("Missing refresh_token.").into_response();
            };
            let rt_hash = sha256_hex_str(raw_rt);
            let mut rec = match state.store.get_refresh_token(&rt_hash) {
                Ok(Some(r)) => r,
                _ => return OAuthApiError::invalid_grant("Invalid refresh_token.").into_response(),
            };

            // Verify client if confidential or provided.
            if let Some(cid) = form.client_id.as_deref()
                && cid != rec.client_id
            {
                return OAuthApiError::invalid_grant("refresh_token client_id mismatch.")
                    .into_response();
            }

            // REUSE DETECTION: presenting an already-rotated token revokes the ENTIRE family!
            if rec.rotated || rec.revoked {
                let revoked_sessions = state
                    .store
                    .revoke_refresh_family(&rec.family_id)
                    .unwrap_or_default();
                for sid in revoked_sessions {
                    state
                        .auth
                        .broadcast_revocation(AuthRevocationEvent::SessionRevoked {
                            session_id: sid,
                            reason: PermissionRevokedReason::SessionRevoked,
                            detail: "Refresh token reuse detected; token family revoked.".into(),
                        });
                }
                let mut details = BTreeMap::new();
                details.insert(
                    "family_id".into(),
                    serde_json::Value::String(rec.family_id.clone()),
                );
                details.insert(
                    "user_id".into(),
                    serde_json::Value::String(rec.user_id.as_str().to_owned()),
                );
                state.auth.record_audit(
                    None,
                    "oauth.refresh_reuse_detected",
                    AuditOutcome::Denied,
                    None,
                    Some(rec.client_id.clone()),
                    details,
                );
                return OAuthApiError::invalid_grant(
                    "Refresh token reuse detected; token family revoked.",
                )
                .into_response();
            }

            let now = Utc::now();
            if rec.expires_at <= now || rec.absolute_expires_at <= now {
                return OAuthApiError::invalid_grant("Refresh token expired.").into_response();
            }
            if let Some(req_res) = form.resource.as_deref().filter(|r| !r.is_empty())
                && req_res.trim_end_matches('/') != rec.resource.trim_end_matches('/')
            {
                return OAuthApiError::invalid_target("Resource indicator mismatch.")
                    .into_response();
            }

            let Ok(Some(user)) = state.store.get_user(&rec.user_id) else {
                return OAuthApiError::invalid_grant("User no longer exists.").into_response();
            };
            if user.disabled {
                return OAuthApiError::invalid_grant("User account is disabled.").into_response();
            }

            // Rotate refresh token atomically.
            rec.rotated = true;
            if let Err(e) = state.store.put_refresh_token(&rec) {
                return e.into_response();
            }

            let new_rt_raw = random_token(32);
            let sliding_exp = (now + Duration::days(state.config.refresh_token_ttl_days))
                .min(rec.absolute_expires_at);
            let new_rt_rec = RefreshTokenRecord {
                token_hash: sha256_hex_str(&new_rt_raw),
                family_id: rec.family_id.clone(),
                session_id: rec.session_id.clone(),
                user_id: rec.user_id.clone(),
                client_id: rec.client_id.clone(),
                scopes: rec.scopes.clone(),
                resource: rec.resource.clone(),
                rotated: false,
                revoked: false,
                created_at: now,
                expires_at: sliding_exp,
                absolute_expires_at: rec.absolute_expires_at,
            };
            if let Err(e) = state.store.put_refresh_token(&new_rt_rec) {
                return e.into_response();
            }

            let (access_token, expires_in) = match state.auth.issue_access_token(
                &rec.user_id,
                &rec.scopes,
                &rec.resource,
                Some(&rec.session_id),
                Some(&rec.client_id),
            ) {
                Ok(pair) => pair,
                Err(e) => return e.into_response(),
            };

            let scope_str = rec
                .scopes
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(" ");

            (
                StatusCode::OK,
                resp_headers,
                Json(TokenResponse {
                    access_token,
                    token_type: "Bearer".into(),
                    expires_in,
                    refresh_token: Some(new_rt_raw),
                    scope: scope_str,
                }),
            )
                .into_response()
        }
        other => OAuthApiError::unsupported_grant_type(format!(
            "Grant type '{other}' is forbidden or unsupported in OAuth 2.1."
        ))
        .into_response(),
    }
}

#[derive(Deserialize)]
pub struct RevokeForm {
    pub token: String,
    #[serde(default)]
    pub client_id: Option<String>,
}

pub async fn revoke_endpoint(
    State(state): State<Arc<AppState>>,
    Form(form): Form<RevokeForm>,
) -> Response {
    if let Err(err) = state.auth.require_embedded_oauth() {
        return err.into_response();
    }
    let token_hash = sha256_hex_str(&form.token);
    if let Ok(Some(rt)) = state.store.get_refresh_token(&token_hash) {
        let revoked_sessions = state
            .store
            .revoke_refresh_family(&rt.family_id)
            .unwrap_or_default();
        for sid in revoked_sessions {
            state
                .auth
                .broadcast_revocation(AuthRevocationEvent::SessionRevoked {
                    session_id: sid,
                    reason: PermissionRevokedReason::SessionRevoked,
                    detail: "Token revoked via /oauth/revoke.".into(),
                });
        }
    }
    let _ = form.client_id;
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    (StatusCode::OK, headers).into_response()
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
