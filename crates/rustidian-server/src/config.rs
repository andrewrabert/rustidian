//! Server configuration and fail-closed security startup guards.

use rustidian_protocol::{AuthMode, ServerLimits};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
};
use url::Url;

/// Runtime configuration for `rustidian-server`.
#[derive(Clone, Debug)]
pub struct ServerConfig {
    /// TCP bind address (defaults to loopback `127.0.0.1:4193`).
    pub listen_addr: SocketAddr,
    /// Optional Unix domain socket path (`0600` permissions on Unix).
    pub unix_socket: Option<PathBuf>,
    /// Persistent server state directory (redb catalog, recovery, collab sidecars, trash, signing key).
    /// Strictly outside any `<vault>/` or `.obsidian/` directory.
    pub state_dir: PathBuf,
    /// Optional root directory under which `POST /v1/vaults` creates/mounts vaults.
    pub vaults_root: Option<PathBuf>,
    /// Initial `(vault_id, root_path)` pairs registered on startup.
    pub initial_vaults: Vec<(String, PathBuf)>,
    /// Authentication mode (`none`, `oauth2-embedded`, or `oauth2-external`).
    pub auth_mode: AuthMode,
    /// Publicly reachable base URL used for OAuth issuer, resource indicators, and metadata.
    pub public_base_url: Option<String>,
    /// Explicit opt-in allowing `auth_mode == none` on non-loopback TCP interfaces.
    pub allow_unauthenticated_remote: bool,
    /// External IdP issuer URL (`oauth2-external` mode).
    pub external_idp_issuer: Option<String>,
    /// External IdP JWKS URI (`oauth2-external` mode).
    pub external_idp_jwks_uri: Option<String>,
    /// Explicit browser `Origin` allowlist for CORS, `/mcp`, and `/collab/ws`.
    pub allowed_origins: Vec<String>,
    /// Optional `(username, password)` initial owner bootstrap in `oauth2-embedded` mode.
    pub bootstrap_owner: Option<(String, String)>,
    /// Optional file path (`0600`) to write an initial owner PAT on first bootstrap.
    pub bootstrap_owner_pat_file: Option<PathBuf>,
    /// Configured protocol & collaboration limits.
    pub limits: ServerLimits,
    /// Access token TTL in seconds (default 900s = 15 min).
    pub access_token_ttl_secs: u64,
    /// Refresh token sliding TTL in days (default 30 days).
    pub refresh_token_ttl_days: i64,
    /// Refresh token absolute max TTL in days (default 90 days).
    pub refresh_token_abs_ttl_days: i64,
}

impl ServerConfig {
    /// Creates a safe default loopback configuration using `state_dir`.
    #[must_use]
    pub fn loopback(state_dir: PathBuf) -> Self {
        Self {
            listen_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4193),
            unix_socket: None,
            state_dir,
            vaults_root: None,
            initial_vaults: Vec::new(),
            auth_mode: AuthMode::None,
            public_base_url: None,
            allow_unauthenticated_remote: false,
            external_idp_issuer: None,
            external_idp_jwks_uri: None,
            allowed_origins: Vec::new(),
            bootstrap_owner: None,
            bootstrap_owner_pat_file: None,
            limits: ServerLimits::default(),
            access_token_ttl_secs: 900,
            refresh_token_ttl_days: 30,
            refresh_token_abs_ttl_days: 90,
        }
    }

    /// Validates fail-closed security invariants before binding any socket.
    pub fn validate_startup(&self) -> Result<(), String> {
        // 1. Refuse non-loopback bind when auth_mode == none unless explicitly overridden.
        if self.auth_mode == AuthMode::None
            && self.unix_socket.is_none()
            && !self.listen_addr.ip().is_loopback()
            && !self.allow_unauthenticated_remote
        {
            return Err(format!(
                "refusing to bind non-loopback address {} with auth_mode=none; \
                 pass --allow-unauthenticated-remote or enable --auth-mode oauth2-embedded",
                self.listen_addr
            ));
        }

        // 2. Refuse non-HTTPS non-loopback `public_base_url` in OAuth modes.
        if self.auth_mode != AuthMode::None
            && let Some(raw) = self.public_base_url.as_deref()
        {
            let parsed =
                Url::parse(raw).map_err(|e| format!("invalid public_base_url '{raw}': {e}"))?;
            let host = parsed.host_str().unwrap_or_default();
            let is_loopback_host = is_loopback_hostname(host);
            match parsed.scheme() {
                "https" => {}
                "http" if is_loopback_host => {}
                scheme => {
                    return Err(format!(
                        "public_base_url must use https:// for non-loopback host '{host}' (got '{scheme}://')"
                    ));
                }
            }
        }

        // 3. In oauth2-external mode, require external issuer URL.
        if self.auth_mode == AuthMode::OAuth2External && self.external_idp_issuer.is_none() {
            return Err(
                "auth_mode=oauth2-external requires --external-idp-issuer to be configured".into(),
            );
        }

        Ok(())
    }

    /// Returns the effective normalized base URL (no trailing slash) used for OAuth metadata
    /// and `WWW-Authenticate` `resource_metadata` links.
    #[must_use]
    pub fn effective_base_url(&self) -> String {
        if let Some(raw) = &self.public_base_url {
            return raw.trim_end_matches('/').to_owned();
        }
        format!("http://{}", self.listen_addr)
    }

    /// Validates an HTTP `Origin` header per `AUTH_AND_MCP.md` §4.3 & §5.1.
    ///
    /// Absent `Origin` is allowed for native desktop/Android/CLI clients.
    /// Present `Origin` MUST match `public_base_url`, a loopback origin, or `allowed_origins`.
    #[must_use]
    pub fn is_allowed_origin(&self, origin: Option<&str>) -> bool {
        let Some(raw) = origin else {
            return true;
        };
        let normalized = raw.trim().trim_end_matches('/');
        if normalized.is_empty() {
            return false;
        }
        if self
            .allowed_origins
            .iter()
            .any(|o| o.trim_end_matches('/').eq_ignore_ascii_case(normalized))
        {
            return true;
        }
        let base = self.effective_base_url();
        if let (Ok(orig_url), Ok(base_url)) = (Url::parse(normalized), Url::parse(&base))
            && orig_url.origin() == base_url.origin()
        {
            return true;
        }
        if let Ok(orig_url) = Url::parse(normalized)
            && matches!(orig_url.scheme(), "http" | "https")
            && orig_url.host_str().is_some_and(is_loopback_hostname)
        {
            return true;
        }
        false
    }
}

/// Returns `true` when `host` is a loopback hostname or IP literal (`localhost`, `127.0.0.1`, `::1`, `[::1]`).
#[must_use]
pub fn is_loopback_hostname(host: &str) -> bool {
    let trimmed = host.trim_start_matches('[').trim_end_matches(']');
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    trimmed.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}
