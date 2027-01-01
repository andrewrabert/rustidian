//! HTTP transport (HTTPS/HTTP via `reqwest` rustls + Unix domain socket via `hyper`),
//! RFC 9457 error parsing, percent-encoding helpers, single-flight OAuth 2.1 token refresh,
//! and OAuth 2.1 PKCE S256 helpers.

use crate::{
    credentials::{CredentialStore, SecretString, StoredCredential},
    error::ClientError,
    registry::{ServerTransport, ValidatedServerUrl, validate_server_url},
    remote::runtime::AsyncGate,
};
use base64::Engine as _;
use chrono::{Duration, Utc};
use http::{HeaderMap, Method, StatusCode};
#[cfg(unix)]
use http::{HeaderName, HeaderValue};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use rustidian_protocol::{
    AuthorizationServerMetadata, DcrRequest, DcrResponse, ProblemCode, ProblemDetails,
    ProtectedResourceMetadata, ServerId, TokenResponse, VaultPath,
};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc};

/// RFC 3986 unreserved characters are left untouched; everything else (including `/`, `:`, `%`, `?`, `#`, spaces) is percent-encoded.
const STRICT_SEGMENT_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Percent-encodes a single URI path segment including `/` -> `%2F`.
/// Required by `AUTH_AND_MCP.md` §6.1 on custom-method endpoints (`:collab`, `:duplicate`, `:outline`, `:properties`, etc.).
#[must_use]
pub fn encode_path_segment(value: &str) -> String {
    utf8_percent_encode(value, STRICT_SEGMENT_ENCODE_SET).to_string()
}

/// Percent-encodes each `/`-delimited segment of a [`VaultPath`], preserving `/` separators
/// for standard REST endpoints (`/notes/{path}`, `/attachments/{path}`, `/locks/{path}`).
#[must_use]
pub fn encode_vault_path_segments(path: &VaultPath) -> String {
    path.as_str()
        .split('/')
        .map(encode_path_segment)
        .collect::<Vec<_>>()
        .join("/")
}

/// Percent-encodes a query parameter key or value.
#[must_use]
pub fn encode_query_component(value: &str) -> String {
    utf8_percent_encode(value, STRICT_SEGMENT_ENCODE_SET).to_string()
}

/// Appends query parameters to a relative path cleanly.
#[must_use]
pub fn append_query(path: &str, params: &[(&str, String)]) -> String {
    if params.is_empty() {
        return path.to_owned();
    }
    let mut out = String::from(path);
    let mut sep = if path.contains('?') { '&' } else { '?' };
    for (k, v) in params {
        out.push(sep);
        sep = '&';
        out.push_str(&encode_query_component(k));
        out.push('=');
        out.push_str(&encode_query_component(v));
    }
    out
}

/// Raw HTTP response payload returned by [`HttpTransport::send_raw`].
#[derive(Clone, Debug)]
pub struct RawHttpResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl RawHttpResponse {
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

/// Low-level HTTP transport supporting HTTPS/HTTP (`reqwest`) and Unix domain sockets (`hyper`).
#[derive(Clone)]
pub struct HttpTransport {
    server_id: ServerId,
    endpoint: ValidatedServerUrl,
    reqwest: reqwest::Client,
    credentials: Arc<dyn CredentialStore>,
    refresh_lock: Arc<AsyncGate>,
}

impl HttpTransport {
    pub fn new(
        server_id: ServerId,
        raw_url: &str,
        allow_insecure_http: bool,
        credentials: Arc<dyn CredentialStore>,
    ) -> Result<Self, ClientError> {
        let endpoint = validate_server_url(raw_url, allow_insecure_http, false)?;
        let builder = reqwest::Client::builder()
            .user_agent(format!("rustidian-client/{}", env!("CARGO_PKG_VERSION")));
        #[cfg(not(target_arch = "wasm32"))]
        let builder = builder.timeout(std::time::Duration::from_secs(60));
        let reqwest = builder
            .build()
            .map_err(|e| ClientError::Transport(format!("failed to build HTTP client: {e}")))?;

        Ok(Self {
            server_id,
            endpoint,
            reqwest,
            credentials,
            refresh_lock: Arc::new(AsyncGate::new()),
        })
    }

    #[must_use]
    pub fn server_id(&self) -> &ServerId {
        &self.server_id
    }

    #[must_use]
    pub fn endpoint(&self) -> &ValidatedServerUrl {
        &self.endpoint
    }

    #[must_use]
    pub fn credentials(&self) -> &Arc<dyn CredentialStore> {
        &self.credentials
    }

    #[must_use]
    pub fn reqwest_client(&self) -> &reqwest::Client {
        &self.reqwest
    }

    /// Builds a full URL for HTTP(S) transports (or `http://localhost<path>` for UDS).
    #[must_use]
    pub fn full_url(&self, relative_path: &str) -> String {
        let rel = if relative_path.starts_with('/') {
            relative_path.to_owned()
        } else {
            format!("/{relative_path}")
        };
        match &self.endpoint.transport {
            ServerTransport::UnixSocket(_) => format!("http://localhost{rel}"),
            _ => format!("{}{rel}", self.endpoint.normalized),
        }
    }

    /// Builds the WebSocket URL (`ws://` or `wss://`) for a given relative path.
    pub fn websocket_url(&self, relative_path: &str) -> Result<String, ClientError> {
        let rel = if relative_path.starts_with('/') {
            relative_path.to_owned()
        } else {
            format!("/{relative_path}")
        };
        match &self.endpoint.transport {
            ServerTransport::Https => Ok(format!(
                "wss://{}{rel}",
                self.endpoint
                    .normalized
                    .strip_prefix("https://")
                    .unwrap_or(&self.endpoint.normalized)
            )),
            ServerTransport::HttpLoopback | ServerTransport::HttpInsecureLan => Ok(format!(
                "ws://{}{rel}",
                self.endpoint
                    .normalized
                    .strip_prefix("http://")
                    .unwrap_or(&self.endpoint.normalized)
            )),
            ServerTransport::UnixSocket(_) => Err(ClientError::Transport(
                "WebSocket over Unix socket uses UnixStream upgrade directly".into(),
            )),
        }
    }

    /// Returns the current bearer token from the credential store, if any.
    pub fn current_bearer(&self) -> Result<Option<String>, ClientError> {
        Ok(self
            .credentials
            .get(&self.server_id)?
            .map(|c| c.bearer_token().to_owned()))
    }

    /// Sends an authenticated HTTP request with automatic single-flight OAuth 2.1
    /// token refresh on `401 Unauthorized`.
    pub async fn send_raw(
        &self,
        method: Method,
        relative_path: &str,
        extra_headers: &[(String, String)],
        body: Option<Vec<u8>>,
        content_type: Option<&str>,
    ) -> Result<RawHttpResponse, ClientError> {
        // Proactively refresh if OAuth token is near expiry.
        if let Ok(Some(cred)) = self.credentials.get(&self.server_id)
            && cred.is_expired(Utc::now(), 30)
        {
            let _ = self.try_refresh_single_flight(cred.bearer_token()).await;
        }

        let used_bearer = self.current_bearer()?;
        let response = self
            .send_once(
                method.clone(),
                relative_path,
                extra_headers,
                body.clone(),
                content_type,
                used_bearer.as_deref(),
            )
            .await?;

        if response.status == StatusCode::UNAUTHORIZED
            && let Some(prev_token) = used_bearer.as_deref()
            && self.try_refresh_single_flight(prev_token).await?
        {
            let new_bearer = self.current_bearer()?;
            let retried = self
                .send_once(
                    method,
                    relative_path,
                    extra_headers,
                    body,
                    content_type,
                    new_bearer.as_deref(),
                )
                .await?;
            return self.check_response(retried);
        }

        self.check_response(response)
    }

    /// Sends a JSON request and deserializes the JSON response body.
    pub async fn request_json<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        method: Method,
        relative_path: &str,
        extra_headers: &[(String, String)],
        body: Option<&Req>,
    ) -> Result<Resp, ClientError> {
        let bytes = match body {
            Some(b) => Some(serde_json::to_vec(b)?),
            None => None,
        };
        let ct = bytes.as_ref().map(|_| "application/json");
        let resp = self
            .send_raw(method, relative_path, extra_headers, bytes, ct)
            .await?;
        serde_json::from_slice(&resp.body)
            .map_err(|e| ClientError::Protocol(format!("failed to decode response JSON: {e}")))
    }

    /// Sends a JSON request expecting `204 No Content` (or empty success body).
    pub async fn request_empty<Req: Serialize>(
        &self,
        method: Method,
        relative_path: &str,
        extra_headers: &[(String, String)],
        body: Option<&Req>,
    ) -> Result<(), ClientError> {
        let bytes = match body {
            Some(b) => Some(serde_json::to_vec(b)?),
            None => None,
        };
        let ct = bytes.as_ref().map(|_| "application/json");
        let _ = self
            .send_raw(method, relative_path, extra_headers, bytes, ct)
            .await?;
        Ok(())
    }

    /// Sends a `GET` request and deserializes JSON.
    pub async fn get_json<Resp: DeserializeOwned>(
        &self,
        relative_path: &str,
    ) -> Result<Resp, ClientError> {
        self.request_json::<(), Resp>(Method::GET, relative_path, &[], None)
            .await
    }

    /// Sends a `POST` request with a JSON body and deserializes JSON.
    pub async fn post_json<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        relative_path: &str,
        body: &Req,
    ) -> Result<Resp, ClientError> {
        self.request_json(Method::POST, relative_path, &[], Some(body))
            .await
    }

    /// Sends a `PUT` request with a JSON body and deserializes JSON.
    pub async fn put_json<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        relative_path: &str,
        extra_headers: &[(String, String)],
        body: &Req,
    ) -> Result<Resp, ClientError> {
        self.request_json(Method::PUT, relative_path, extra_headers, Some(body))
            .await
    }

    /// Sends a `PATCH` request with a JSON body and deserializes JSON.
    pub async fn patch_json<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        relative_path: &str,
        extra_headers: &[(String, String)],
        body: &Req,
    ) -> Result<Resp, ClientError> {
        self.request_json(Method::PATCH, relative_path, extra_headers, Some(body))
            .await
    }

    /// Sends a `DELETE` request expecting empty `204` or `200` response.
    pub async fn delete_empty(&self, relative_path: &str) -> Result<(), ClientError> {
        self.request_empty::<()>(Method::DELETE, relative_path, &[], None)
            .await
    }

    async fn send_once(
        &self,
        method: Method,
        relative_path: &str,
        extra_headers: &[(String, String)],
        body: Option<Vec<u8>>,
        content_type: Option<&str>,
        bearer: Option<&str>,
    ) -> Result<RawHttpResponse, ClientError> {
        match &self.endpoint.transport {
            #[cfg(unix)]
            ServerTransport::UnixSocket(socket_path) => {
                send_unix_http1(
                    socket_path,
                    method,
                    relative_path,
                    extra_headers,
                    body,
                    content_type,
                    bearer,
                )
                .await
            }
            #[cfg(not(unix))]
            ServerTransport::UnixSocket(_) => Err(ClientError::from_problem(
                ProblemDetails::capability_unsupported(
                    "Unix domain sockets are not supported on this platform.",
                ),
            )),
            _ => {
                let url = self.full_url(relative_path);
                let mut builder = self.reqwest.request(method, &url);
                builder = builder.header("Accept", "application/json");
                if let Some(tok) = bearer {
                    builder = builder.bearer_auth(tok);
                }
                if let Some(ct) = content_type {
                    builder = builder.header("Content-Type", ct);
                }
                for (k, v) in extra_headers {
                    builder = builder.header(k.as_str(), v.as_str());
                }
                if let Some(bytes) = body {
                    builder = builder.body(bytes);
                }
                let resp = builder
                    .send()
                    .await
                    .map_err(|e| ClientError::Transport(e.to_string()))?;
                let status = resp.status();
                let headers = resp.headers().clone();
                let bytes = resp
                    .bytes()
                    .await
                    .map_err(|e| ClientError::Transport(e.to_string()))?
                    .to_vec();
                Ok(RawHttpResponse {
                    status,
                    headers,
                    body: bytes,
                })
            }
        }
    }

    fn check_response(&self, resp: RawHttpResponse) -> Result<RawHttpResponse, ClientError> {
        if resp.status.is_success() {
            return Ok(resp);
        }
        Err(parse_error_response(resp.status, &resp.body))
    }

    /// Single-flight OAuth 2.1 refresh: concurrent `401` callers serialize on `refresh_lock`,
    /// check if another caller already rotated the token, and otherwise perform one refresh.
    async fn try_refresh_single_flight(&self, failed_token: &str) -> Result<bool, ClientError> {
        let _guard = self.refresh_lock.lock().await;
        let Some(current) = self.credentials.get(&self.server_id)? else {
            return Ok(false);
        };
        if current.bearer_token() != failed_token {
            // Another concurrent request already refreshed the credential!
            return Ok(true);
        }
        let StoredCredential::OAuth2 {
            refresh_token: Some(refresh),
            client_id,
            resource,
            token_endpoint: Some(token_endpoint),
            revocation_endpoint,
            ..
        } = current
        else {
            return Ok(false);
        };

        let token_resp = refresh_oauth_token(
            &self.reqwest,
            &token_endpoint,
            refresh.expose(),
            client_id.as_deref(),
            resource.as_deref(),
        )
        .await
        .map_err(|e| ClientError::AuthRequired(format!("OAuth token refresh failed: {e}")))?;

        let expires_at = Some(Utc::now() + Duration::seconds(token_resp.expires_in as i64));
        let scopes = token_resp
            .scope
            .split_whitespace()
            .map(ToOwned::to_owned)
            .collect();
        let next = StoredCredential::OAuth2 {
            access_token: SecretString::new(token_resp.access_token),
            refresh_token: token_resp
                .refresh_token
                .map(SecretString::new)
                .or(Some(refresh)),
            expires_at,
            client_id,
            resource,
            token_endpoint: Some(token_endpoint),
            revocation_endpoint,
            scopes,
        };
        self.credentials.set(&self.server_id, next)?;
        Ok(true)
    }
}

/// Parses an RFC 9457 `application/problem+json` response into [`ClientError::Problem`],
/// falling back gracefully to a synthesized [`ProblemDetails`] for plain error bodies.
#[must_use]
pub fn parse_error_response(status: StatusCode, body: &[u8]) -> ClientError {
    if let Ok(problem) = serde_json::from_slice::<ProblemDetails>(body) {
        return ClientError::from_problem(problem);
    }
    let detail = String::from_utf8_lossy(body).trim().to_owned();
    let code = match status.as_u16() {
        400 => ProblemCode::InvalidRequest,
        401 => ProblemCode::Unauthorized,
        403 => ProblemCode::Forbidden,
        404 => ProblemCode::NotFound,
        409 => ProblemCode::Conflict,
        412 => ProblemCode::RevisionMismatch,
        413 => ProblemCode::PayloadTooLarge,
        415 => ProblemCode::UnsupportedMediaType,
        422 => ProblemCode::UnprocessableEntity,
        423 => ProblemCode::Locked,
        429 => ProblemCode::RateLimited,
        501 => ProblemCode::CapabilityUnsupported,
        503 => ProblemCode::ServiceUnavailable,
        _ => ProblemCode::InternalError,
    };
    let mut problem = ProblemDetails::new(
        code,
        if detail.is_empty() {
            format!(
                "HTTP {} {}",
                status.as_u16(),
                status.canonical_reason().unwrap_or("")
            )
        } else {
            detail
        },
    );
    problem.status = status.as_u16();
    ClientError::from_problem(problem)
}

#[cfg(unix)]
async fn send_unix_http1(
    socket_path: &std::path::Path,
    method: Method,
    relative_path: &str,
    extra_headers: &[(String, String)],
    body: Option<Vec<u8>>,
    content_type: Option<&str>,
    bearer: Option<&str>,
) -> Result<RawHttpResponse, ClientError> {
    use http_body_util::{BodyExt, Full};
    use hyper::body::Bytes;
    use hyper_util::rt::TokioIo;
    use tokio::net::UnixStream;

    let stream = UnixStream::connect(socket_path)
        .await
        .map_err(|e| ClientError::Transport(format!("Unix socket connect failed: {e}")))?;
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(|e| ClientError::Transport(format!("HTTP/1 UDS handshake failed: {e}")))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let uri = if relative_path.starts_with('/') {
        relative_path.to_owned()
    } else {
        format!("/{relative_path}")
    };
    let mut req_builder = hyper::Request::builder()
        .method(method)
        .uri(&uri)
        .header("Host", "localhost")
        .header("Accept", "application/json");
    if let Some(tok) = bearer {
        req_builder = req_builder.header("Authorization", format!("Bearer {tok}"));
    }
    if let Some(ct) = content_type {
        req_builder = req_builder.header("Content-Type", ct);
    }
    for (k, v) in extra_headers {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|e| ClientError::Protocol(format!("invalid header name '{k}': {e}")))?;
        let val = HeaderValue::from_str(v)
            .map_err(|e| ClientError::Protocol(format!("invalid header value: {e}")))?;
        req_builder = req_builder.header(name, val);
    }
    let payload = Full::new(Bytes::from(body.unwrap_or_default()));
    let request = req_builder
        .body(payload)
        .map_err(|e| ClientError::Protocol(format!("failed to build UDS request: {e}")))?;

    let resp = sender
        .send_request(request)
        .await
        .map_err(|e| ClientError::Transport(format!("UDS request failed: {e}")))?;
    let status = resp.status();
    let headers = resp.headers().clone();
    let collected = resp
        .into_body()
        .collect()
        .await
        .map_err(|e| ClientError::Transport(format!("UDS body read failed: {e}")))?;
    Ok(RawHttpResponse {
        status,
        headers,
        body: collected.to_bytes().to_vec(),
    })
}

// ============================================================================
// OAuth 2.1 PKCE (S256), Discovery, DCR, Token Exchange, Refresh & Revoke
// ============================================================================

/// Ephemeral PKCE S256 verifier, challenge, and CSRF state bundle.
#[derive(Clone, Debug)]
pub struct PkceChallenge {
    pub verifier: SecretString,
    pub challenge: String,
    pub state: String,
}

/// Generates an RFC 7636 PKCE S256 `code_verifier` (64 random bytes base64url),
/// `code_challenge = BASE64URL_NO_PAD(SHA256(verifier))`, and 32-byte CSRF `state`.
#[must_use]
pub fn generate_pkce() -> PkceChallenge {
    let mut verifier_raw = [0u8; 64];
    let mut state_raw = [0u8; 32];
    fill_csprng(&mut verifier_raw);
    fill_csprng(&mut state_raw);
    let verifier = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(verifier_raw);
    let challenge_digest = Sha256::digest(verifier.as_bytes());
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(challenge_digest);
    let state = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(state_raw);
    PkceChallenge {
        verifier: SecretString::new(verifier),
        challenge,
        state,
    }
}

/// Constructs an OAuth 2.1 authorization URL with mandatory PKCE `S256` and RFC 8707 `resource`.
pub fn build_authorize_url(
    authorization_endpoint: &str,
    client_id: &str,
    redirect_uri: &str,
    scopes: &[&str],
    resource: &str,
    pkce: &PkceChallenge,
) -> Result<String, ClientError> {
    let mut url = url::Url::parse(authorization_endpoint)
        .map_err(|e| ClientError::Protocol(format!("invalid authorization_endpoint: {e}")))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code");
        q.append_pair("client_id", client_id);
        q.append_pair("redirect_uri", redirect_uri);
        q.append_pair("scope", &scopes.join(" "));
        q.append_pair("state", &pkce.state);
        q.append_pair("code_challenge", &pkce.challenge);
        q.append_pair("code_challenge_method", "S256");
        q.append_pair("resource", resource);
    }
    Ok(url.into())
}

/// Performs RFC 9728 + RFC 8414 OAuth 2.1 discovery against a server base URL.
pub async fn discover_oauth(
    http: &HttpTransport,
) -> Result<(ProtectedResourceMetadata, AuthorizationServerMetadata), ClientError> {
    // Enforce HTTPS or loopback for OAuth flows per AUTH_AND_MCP.md §2.2.
    let _ = validate_server_url(&http.endpoint.normalized, false, true)?;
    let prm: ProtectedResourceMetadata = http
        .get_json("/.well-known/oauth-protected-resource")
        .await?;
    let as_issuer = prm.authorization_servers.first().ok_or_else(|| {
        ClientError::Protocol("protected resource metadata lists no authorization_servers".into())
    })?;
    let as_url = format!(
        "{}/.well-known/oauth-authorization-server",
        as_issuer.trim_end_matches('/')
    );
    let resp = http
        .reqwest
        .get(&as_url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| ClientError::Transport(e.to_string()))?;
    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| ClientError::Transport(e.to_string()))?;
    if !status.is_success() {
        return Err(parse_error_response(status, &bytes));
    }
    let asm: AuthorizationServerMetadata = serde_json::from_slice(&bytes)?;
    if !asm
        .code_challenge_methods_supported
        .iter()
        .any(|m| m == "S256")
    {
        return Err(ClientError::Protocol(
            "authorization server does not advertise PKCE S256 support".into(),
        ));
    }
    Ok((prm, asm))
}

/// Performs RFC 7591 Dynamic Client Registration against `registration_endpoint`.
pub async fn register_dcr(
    client: &reqwest::Client,
    registration_endpoint: &str,
    req: &DcrRequest,
) -> Result<DcrResponse, ClientError> {
    let resp = client
        .post(registration_endpoint)
        .header("Accept", "application/json")
        .json(req)
        .send()
        .await
        .map_err(|e| ClientError::Transport(e.to_string()))?;
    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| ClientError::Transport(e.to_string()))?;
    if !status.is_success() {
        return Err(parse_error_response(status, &bytes));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

/// Exchanges an OAuth 2.1 authorization code + PKCE `code_verifier` + RFC 8707 `resource`
/// at `token_endpoint`.
pub async fn exchange_code(
    client: &reqwest::Client,
    token_endpoint: &str,
    code: &str,
    code_verifier: &str,
    redirect_uri: &str,
    client_id: &str,
    resource: &str,
) -> Result<TokenResponse, ClientError> {
    let mut form = BTreeMap::new();
    form.insert("grant_type", "authorization_code");
    form.insert("code", code);
    form.insert("code_verifier", code_verifier);
    form.insert("redirect_uri", redirect_uri);
    form.insert("client_id", client_id);
    form.insert("resource", resource);
    let resp = client
        .post(token_endpoint)
        .header("Accept", "application/json")
        .form(&form)
        .send()
        .await
        .map_err(|e| ClientError::Transport(e.to_string()))?;
    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| ClientError::Transport(e.to_string()))?;
    if !status.is_success() {
        return Err(parse_error_response(status, &bytes));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

/// Refreshes an OAuth 2.1 access token using a rotating `refresh_token`.
pub async fn refresh_oauth_token(
    client: &reqwest::Client,
    token_endpoint: &str,
    refresh_token: &str,
    client_id: Option<&str>,
    resource: Option<&str>,
) -> Result<TokenResponse, ClientError> {
    let mut form = BTreeMap::new();
    form.insert("grant_type", "refresh_token");
    form.insert("refresh_token", refresh_token);
    if let Some(cid) = client_id {
        form.insert("client_id", cid);
    }
    if let Some(res) = resource {
        form.insert("resource", res);
    }
    let resp = client
        .post(token_endpoint)
        .header("Accept", "application/json")
        .form(&form)
        .send()
        .await
        .map_err(|e| ClientError::Transport(e.to_string()))?;
    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| ClientError::Transport(e.to_string()))?;
    if !status.is_success() {
        return Err(parse_error_response(status, &bytes));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

/// Revokes an OAuth 2.1 access or refresh token per RFC 7009.
pub async fn revoke_oauth_token(
    client: &reqwest::Client,
    revocation_endpoint: &str,
    token: &str,
    client_id: Option<&str>,
) -> Result<(), ClientError> {
    let mut form = BTreeMap::new();
    form.insert("token", token);
    if let Some(cid) = client_id {
        form.insert("client_id", cid);
    }
    let resp = client
        .post(revocation_endpoint)
        .form(&form)
        .send()
        .await
        .map_err(|e| ClientError::Transport(e.to_string()))?;
    let status = resp.status();
    if !status.is_success() {
        let bytes = resp.bytes().await.unwrap_or_default();
        return Err(parse_error_response(status, &bytes));
    }
    Ok(())
}

fn fill_csprng(out: &mut [u8]) {
    #[cfg(unix)]
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        if f.read_exact(out).is_ok() {
            return;
        }
    }
    fastrand::fill(out);
}
