//! Server profile registry (`servers.json`), backwards-compatible `vaults.json`
//! v2 migration, and strict server URL transport security validation.
//!
//! Hard invariant: **zero** secrets, OAuth tokens, or PATs are ever stored in
//! `servers.json` or `vaults.json`.

use crate::error::ClientError;
use chrono::{DateTime, Utc};
use rustidian_protocol::{AuthMode, ProblemDetails, ServerId, VaultId};
use serde::{Deserialize, Serialize};
#[cfg(not(target_arch = "wasm32"))]
use std::{fs, io::Write, path::Path};
use std::{net::IpAddr, path::PathBuf};
use url::Url;

/// Underlying network/IPC transport kind for a configured server URL.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerTransport {
    Https,
    HttpLoopback,
    HttpInsecureLan,
    UnixSocket(PathBuf),
}

/// Validated, normalized server endpoint metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedServerUrl {
    /// Canonical base URL without trailing slash (or `unix:///abs/path.sock`).
    pub normalized: String,
    pub transport: ServerTransport,
    pub is_loopback: bool,
    pub is_tls: bool,
    /// Whether OAuth 2.1 interactive authentication is permitted on this transport.
    pub oauth_allowed: bool,
}

/// Validates and normalizes a server endpoint URL according to Rustidian's
/// transport security policy (`USER_MANAGEMENT_UI.md` §2.3 & `AUTH_AND_MCP.md` §2.2):
///
/// - `https://...` is always allowed (`oauth_allowed = true`).
/// - `unix:///abs/path.sock` is allowed on Unix (`is_loopback = true`, `oauth_allowed = false`).
/// - Loopback `http://127.0.0.1`, `http://[::1]`, `http://localhost` is allowed without opt-in
///   (`is_loopback = true`, `oauth_allowed = true`).
/// - Non-loopback `http://...` is **blocked** unless `allow_insecure_http == true`,
///   and **always forbidden when `for_oauth == true`**.
/// - Embedded credentials (`user:pass@host`), query strings, and fragments are rejected.
pub fn validate_server_url(
    raw: &str,
    allow_insecure_http: bool,
    for_oauth: bool,
) -> Result<ValidatedServerUrl, ClientError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ClientError::from_problem(ProblemDetails::invalid_request(
            "Server URL must not be empty.",
        )));
    }
    if trimmed.bytes().any(|b| b == 0 || b.is_ascii_control()) {
        return Err(ClientError::from_problem(ProblemDetails::invalid_request(
            "Server URL must not contain control characters.",
        )));
    }

    if let Some(rest) = trimmed.strip_prefix("unix://") {
        #[cfg(not(unix))]
        {
            let _ = rest;
            return Err(ClientError::from_problem(
                ProblemDetails::capability_unsupported(
                    "Unix domain sockets are only supported on Unix platforms.",
                ),
            ));
        }
        #[cfg(unix)]
        {
            if rest.contains('?') || rest.contains('#') {
                return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                    "Unix socket URL must not include query strings or fragments.",
                )));
            }
            if !rest.starts_with('/') || rest.len() < 2 {
                return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                    "Unix socket URL must be an absolute path (unix:///path/to/server.sock).",
                )));
            }
            if rest.split('/').any(|seg| seg == "..") {
                return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                    "Unix socket path must not contain '..' segments.",
                )));
            }
            let normalized_path = rest.trim_end_matches('/');
            if normalized_path.is_empty() {
                return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                    "Unix socket path must name a socket file.",
                )));
            }
            return Ok(ValidatedServerUrl {
                normalized: format!("unix://{normalized_path}"),
                transport: ServerTransport::UnixSocket(PathBuf::from(normalized_path)),
                is_loopback: true,
                is_tls: false,
                oauth_allowed: false,
            });
        }
    }

    let parsed = Url::parse(trimmed).map_err(|err| {
        ClientError::from_problem(ProblemDetails::invalid_request(format!(
            "Invalid server URL: {err}"
        )))
    })?;

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ClientError::from_problem(ProblemDetails::invalid_request(
            "Server URL must not embed credentials (user:pass@host).",
        )));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(ClientError::from_problem(ProblemDetails::invalid_request(
            "Server URL must not contain query parameters or fragments.",
        )));
    }

    let host = parsed.host_str().ok_or_else(|| {
        ClientError::from_problem(ProblemDetails::invalid_request(
            "Server URL must include a host.",
        ))
    })?;

    let is_loopback = is_loopback_host(host);
    let normalized = parsed.as_str().trim_end_matches('/').to_owned();

    match parsed.scheme() {
        "https" => Ok(ValidatedServerUrl {
            normalized,
            transport: ServerTransport::Https,
            is_loopback,
            is_tls: true,
            oauth_allowed: true,
        }),
        "http" => {
            if is_loopback {
                Ok(ValidatedServerUrl {
                    normalized,
                    transport: ServerTransport::HttpLoopback,
                    is_loopback: true,
                    is_tls: false,
                    oauth_allowed: true,
                })
            } else if for_oauth {
                Err(ClientError::from_problem(ProblemDetails::invalid_request(
                    "HTTPS is required for OAuth 2.1 sign-in on non-loopback servers.",
                )))
            } else if !allow_insecure_http {
                Err(ClientError::from_problem(ProblemDetails::invalid_request(
                    "Plain HTTP on non-loopback hosts is blocked by default. Use HTTPS or explicitly opt in with allow_insecure_http for a trusted private network.",
                )))
            } else {
                Ok(ValidatedServerUrl {
                    normalized,
                    transport: ServerTransport::HttpInsecureLan,
                    is_loopback: false,
                    is_tls: false,
                    oauth_allowed: false,
                })
            }
        }
        other => Err(ClientError::from_problem(ProblemDetails::invalid_request(
            format!("Unsupported server URL scheme '{other}'. Use https://, http://, or unix://."),
        ))),
    }
}

fn is_loopback_host(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare.eq_ignore_ascii_case("localhost") {
        return true;
    }
    bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Persisted remote server profile (zero secrets stored!).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerProfile {
    pub id: ServerId,
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub allow_insecure_http: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_mode: Option<AuthMode>,
    #[serde(default)]
    pub pinned_vaults: Vec<VaultId>,
    pub created_at: DateTime<Utc>,
}

/// Target for the user's configured default startup vault.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DefaultVaultTarget {
    Local {
        path: PathBuf,
    },
    Remote {
        server_id: ServerId,
        vault_id: VaultId,
    },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ServersFile {
    version: u32,
    #[serde(default)]
    servers: Vec<ServerProfile>,
}

/// Backwards-compatible `vaults.json` v2 structure.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultsRegistryV2 {
    pub version: u32,
    #[serde(default)]
    pub local_roots: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_vault: Option<DefaultVaultTarget>,
}

/// Manages `$XDG_DATA_HOME/rustidian/servers.json` and `vaults.json` v2 migration.
#[derive(Clone, Debug)]
pub struct ClientRegistry {
    data_dir: PathBuf,
}

impl ClientRegistry {
    #[must_use]
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
        }
    }

    #[must_use]
    pub fn servers_path(&self) -> PathBuf {
        self.data_dir.join("servers.json")
    }

    #[must_use]
    pub fn vaults_path(&self) -> PathBuf {
        self.data_dir.join("vaults.json")
    }

    /// Loads all saved server profiles from `servers.json` (or browser `localStorage` on `wasm32`).
    pub fn list_servers(&self) -> Result<Vec<ServerProfile>, ClientError> {
        #[cfg(target_arch = "wasm32")]
        {
            let Some(raw) = web_storage_get(WEB_SERVERS_KEY) else {
                return Ok(Vec::new());
            };
            let file: ServersFile = serde_json::from_str(&raw)?;
            Ok(file.servers)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let path = self.servers_path();
            if !path.exists() {
                return Ok(Vec::new());
            }
            let bytes = fs::read(&path)?;
            let file: ServersFile = serde_json::from_slice(&bytes)?;
            Ok(file.servers)
        }
    }

    /// Adds or updates a validated server profile in `servers.json`.
    pub fn upsert_server(&self, mut profile: ServerProfile) -> Result<ServerProfile, ClientError> {
        if profile.id.is_local() {
            return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                "Cannot register a remote server with reserved id 'local'.",
            )));
        }
        let validated = validate_server_url(&profile.url, profile.allow_insecure_http, false)?;
        profile.url = validated.normalized;

        let mut servers = self.list_servers()?;
        if let Some(existing) = servers.iter_mut().find(|s| s.id == profile.id) {
            *existing = profile.clone();
        } else {
            servers.push(profile.clone());
        }
        self.save_servers(&servers)?;
        Ok(profile)
    }

    /// Removes a server profile by `server_id`.
    pub fn remove_server(&self, server_id: &ServerId) -> Result<bool, ClientError> {
        let mut servers = self.list_servers()?;
        let before = servers.len();
        servers.retain(|s| &s.id != server_id);
        let removed = servers.len() != before;
        if removed {
            self.save_servers(&servers)?;
        }
        Ok(removed)
    }

    fn save_servers(&self, servers: &[ServerProfile]) -> Result<(), ClientError> {
        let file = ServersFile {
            version: 1,
            servers: servers.to_vec(),
        };
        #[cfg(target_arch = "wasm32")]
        {
            let json = serde_json::to_string(&file)?;
            web_storage_set(WEB_SERVERS_KEY, &json)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let bytes = serde_json::to_vec_pretty(&file)?;
            atomic_write_json(&self.servers_path(), &bytes)
        }
    }

    /// Reads `vaults.json`, transparently migrating v1 formats (a bare JSON array of
    /// local paths or `{ "recent": [...], "default": "..." }`) into [`VaultsRegistryV2`].
    pub fn load_vaults(&self) -> Result<VaultsRegistryV2, ClientError> {
        #[cfg(target_arch = "wasm32")]
        let bytes = match web_storage_get(WEB_VAULTS_KEY) {
            Some(raw) => raw.into_bytes(),
            None => {
                return Ok(VaultsRegistryV2 {
                    version: 2,
                    local_roots: Vec::new(),
                    default_vault: None,
                });
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        let bytes = {
            let path = self.vaults_path();
            if !path.exists() {
                return Ok(VaultsRegistryV2 {
                    version: 2,
                    local_roots: Vec::new(),
                    default_vault: None,
                });
            }
            fs::read(&path)?
        };
        let value: serde_json::Value = serde_json::from_slice(&bytes)?;
        if let Ok(v2) = serde_json::from_value::<VaultsRegistryV2>(value.clone())
            && v2.version >= 2
        {
            return Ok(v2);
        }

        // Legacy v1 migration:
        // 1) Plain JSON array of path strings: `["/path/a", "/path/b"]`
        // 2) Object with `recent`/`roots` array and optional `default`/`default_vault` string
        let mut local_roots = Vec::new();
        let mut default_vault = None;
        if let Some(arr) = value.as_array() {
            for item in arr {
                if let Some(s) = item.as_str() {
                    local_roots.push(PathBuf::from(s));
                }
            }
        } else if let Some(obj) = value.as_object() {
            for key in ["local_roots", "roots", "recent", "vaults"] {
                if let Some(arr) = obj.get(key).and_then(serde_json::Value::as_array) {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            local_roots.push(PathBuf::from(s));
                        }
                    }
                    break;
                }
            }
            if let Some(def) = obj
                .get("default")
                .or_else(|| obj.get("default_vault"))
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
            {
                default_vault = Some(DefaultVaultTarget::Local {
                    path: PathBuf::from(def),
                });
            }
        }
        Ok(VaultsRegistryV2 {
            version: 2,
            local_roots,
            default_vault,
        })
    }

    /// Saves `vaults.json` in v2 format atomically.
    pub fn save_vaults(&self, mut registry: VaultsRegistryV2) -> Result<(), ClientError> {
        registry.version = 2;
        #[cfg(target_arch = "wasm32")]
        {
            let json = serde_json::to_string(&registry)?;
            web_storage_set(WEB_VAULTS_KEY, &json)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let bytes = serde_json::to_vec_pretty(&registry)?;
            atomic_write_json(&self.vaults_path(), &bytes)
        }
    }
}

#[cfg(target_arch = "wasm32")]
const WEB_SERVERS_KEY: &str = "rustidian.servers.v1";

#[cfg(target_arch = "wasm32")]
const WEB_VAULTS_KEY: &str = "rustidian.vaults.v2";

#[cfg(target_arch = "wasm32")]
fn web_storage_get(key: &str) -> Option<String> {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|storage| storage.get_item(key).ok().flatten())
}

#[cfg(target_arch = "wasm32")]
fn web_storage_set(key: &str, value: &str) -> Result<(), ClientError> {
    let storage = web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .ok_or_else(|| ClientError::Io("Browser localStorage is unavailable.".into()))?;
    storage
        .set_item(key, value)
        .map_err(|_| ClientError::Io("Failed to persist registry to browser localStorage.".into()))
}

#[cfg(not(target_arch = "wasm32"))]
fn atomic_write_json(target: &Path, bytes: &[u8]) -> Result<(), ClientError> {
    let parent = target
        .parent()
        .ok_or_else(|| ClientError::Io("registry file has no parent directory".into()))?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(target)
        .map_err(|e| ClientError::Io(e.error.to_string()))?;
    Ok(())
}
