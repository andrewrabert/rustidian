//! Mode 1 (Local Embedded) [`ServerClient`] and [`VaultBackend`] implementations
//! wrapping `rustidian-core` directly with zero sockets, zero Tokio overhead,
//! and `collab() -> None`.

pub mod assets;
pub mod history;
pub mod profile;
pub mod vault;

use crate::{
    error::ClientError,
    local::{assets::LocalAssetProvider, profile::LocalProfileClient, vault::LocalVaultBackend},
    traits::{
        AccountClient, AdminClient, AssetProvider, BoxFuture, ProfileClient, ServerClient,
        VaultBackend,
    },
};
use chrono::Utc;
use rustidian_core::{
    snapshot::{path_to_vault_path, sha256_hex},
    url_scheme,
    vault::Vault,
};
use rustidian_protocol::{
    AppUriScheme, AuthMode, CreateVaultRequest, HealthResponse, HealthStatus, PrincipalInfo,
    ProblemDetails, ResolvedAppUri, ServerCapabilities, ServerFeatures, ServerId, ServerLimits,
    UpdateVaultRequest, VaultCapabilities, VaultDetailDto, VaultId, VaultIdentity, VaultPath,
    VaultPermission, VaultSummary,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Instant,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LocalVaultRecord {
    id: VaultId,
    name: String,
    root: PathBuf,
    #[serde(default)]
    pinned: bool,
    created_at: chrono::DateTime<Utc>,
}

/// Mode 1 (Local Embedded) implementation of [`ServerClient`].
pub struct LocalClient {
    server_id: ServerId,
    state_dir: PathBuf,
    vaults_root: Option<PathBuf>,
    started_at: Instant,
    vaults: RwLock<BTreeMap<VaultId, LocalVaultRecord>>,
    profile: LocalProfileClient,
    assets: Arc<LocalAssetProvider>,
}

impl LocalClient {
    /// Creates a registry-backed local client storing operational state under `state_dir`.
    /// Never touches real XDG directories unless the caller explicitly passes them.
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        let state_dir = state_dir.into();
        let profile = LocalProfileClient::new(&state_dir);
        let assets = Arc::new(LocalAssetProvider::new());
        let client = Self {
            server_id: ServerId::local(),
            state_dir,
            vaults_root: None,
            started_at: Instant::now(),
            vaults: RwLock::new(BTreeMap::new()),
            profile,
            assets,
        };
        let _ = client.load_catalog();
        client
    }

    /// Creates a local client pre-registered for a single vault directory (ideal for
    /// single-folder desktop open, `rustidian-cli --local`, and conformance tests).
    pub fn for_vault_dir(
        vault_root: impl Into<PathBuf>,
        state_dir: impl Into<PathBuf>,
    ) -> Result<(Self, VaultId), ClientError> {
        let root = vault_root.into();
        let canonical = root.canonicalize().map_err(|e| {
            ClientError::from_problem(ProblemDetails::not_found(format!(
                "Cannot open local vault directory '{}': {e}",
                root.display()
            )))
        })?;
        if !canonical.is_dir() {
            return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                format!("'{}' is not a directory.", canonical.display()),
            )));
        }
        let client = Self::new(state_dir);
        let id = client.register_vault_dir(&canonical, None)?;
        Ok((client, id))
    }

    /// Configures a base directory used when `create_vault` is called with relative `subdir`.
    #[must_use]
    pub fn with_vaults_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.vaults_root = Some(root.into());
        self
    }

    /// Registers an existing directory on disk as a local vault and returns its [`VaultId`].
    pub fn register_vault_dir(
        &self,
        root: &Path,
        custom_id: Option<VaultId>,
    ) -> Result<VaultId, ClientError> {
        let canonical = root.canonicalize()?;
        if !canonical.is_dir() {
            return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                format!("'{}' is not a directory.", canonical.display()),
            )));
        }
        let name = canonical
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "vault".into());
        let id = match custom_id {
            Some(id) => VaultId::validated(id.0)
                .map_err(|e| ClientError::from_problem(ProblemDetails::invalid_request(e)))?,
            None => derive_vault_id(&canonical),
        };
        let record = LocalVaultRecord {
            id: id.clone(),
            name,
            root: canonical.clone(),
            pinned: false,
            created_at: Utc::now(),
        };
        self.assets.register_vault(id.clone(), canonical);
        {
            let mut vaults = self.vaults.write().unwrap_or_else(|e| e.into_inner());
            vaults.insert(id.clone(), record);
        }
        let _ = self.save_catalog();
        Ok(id)
    }

    fn catalog_path(&self) -> PathBuf {
        self.state_dir.join("local-vaults.json")
    }

    fn load_catalog(&self) -> Result<(), ClientError> {
        let path = self.catalog_path();
        if !path.exists() {
            return Ok(());
        }
        let bytes = fs::read(&path)?;
        let records: Vec<LocalVaultRecord> = serde_json::from_slice(&bytes)?;
        let mut vaults = self.vaults.write().unwrap_or_else(|e| e.into_inner());
        for rec in records {
            if rec.root.is_dir() {
                self.assets.register_vault(rec.id.clone(), rec.root.clone());
                vaults.insert(rec.id.clone(), rec);
            }
        }
        Ok(())
    }

    fn save_catalog(&self) -> Result<(), ClientError> {
        let records: Vec<LocalVaultRecord> = {
            let vaults = self.vaults.read().unwrap_or_else(|e| e.into_inner());
            vaults.values().cloned().collect()
        };
        fs::create_dir_all(&self.state_dir)?;
        let bytes = serde_json::to_vec_pretty(&records)?;
        let mut temp = tempfile::NamedTempFile::new_in(&self.state_dir)?;
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(self.catalog_path())
            .map_err(|e| ClientError::Io(e.error.to_string()))?;
        Ok(())
    }

    fn build_summary(rec: &LocalVaultRecord) -> VaultSummary {
        match Vault::list_cancellable(&rec.root, false, || false) {
            Ok(listing) => VaultSummary {
                id: rec.id.clone(),
                name: rec.name.clone(),
                pinned: rec.pinned,
                loose: listing.loose,
                permission: VaultPermission::Admin,
                note_count: listing.notes.len() as u64,
                attachment_count: listing.attachments.len() as u64,
                folder_count: listing.folders.len() as u64,
                revision: 1,
                content_indexed: false,
            },
            Err(_) => VaultSummary {
                id: rec.id.clone(),
                name: rec.name.clone(),
                pinned: rec.pinned,
                loose: false,
                permission: VaultPermission::Admin,
                note_count: 0,
                attachment_count: 0,
                folder_count: 0,
                revision: 1,
                content_indexed: false,
            },
        }
    }

    fn build_detail(rec: &LocalVaultRecord) -> VaultDetailDto {
        let summary = Self::build_summary(rec);
        let etag = format!(
            "local-{}",
            &sha256_hex(format!("{}:{}:{}", rec.id, rec.name, rec.pinned).as_bytes())[..16]
        );
        VaultDetailDto {
            summary,
            etag,
            default_permission: VaultPermission::Admin,
            index_time_ms: None,
            warnings: Vec::new(),
            created_at: Some(rec.created_at),
        }
    }

    fn local_capabilities() -> VaultCapabilities {
        #[cfg(target_os = "android")]
        {
            VaultCapabilities::local_android()
        }
        #[cfg(not(target_os = "android"))]
        {
            VaultCapabilities::local_desktop()
        }
    }
}

impl ServerClient for LocalClient {
    fn server_id(&self) -> &ServerId {
        &self.server_id
    }

    fn health(&self) -> BoxFuture<'_, Result<HealthResponse, ClientError>> {
        let resp = HealthResponse {
            status: HealthStatus::Ok,
            uptime_seconds: self.started_at.elapsed().as_secs(),
            timestamp: Some(Utc::now()),
        };
        Box::pin(async move { Ok(resp) })
    }

    fn capabilities(&self) -> BoxFuture<'_, Result<ServerCapabilities, ClientError>> {
        let caps = ServerCapabilities {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            api_version: "v1".to_owned(),
            auth_mode: AuthMode::None,
            issuer: None,
            mcp_protocol_versions: Vec::new(),
            features: ServerFeatures {
                oauth_dcr: false,
                oauth_cimd: false,
                sse_events: true,
                realtime_collab: false,
                file_recovery: true,
                dataview_table: true,
                excalidraw: true,
                html_import: true,
                paged_large_files: true,
            },
            limits: ServerLimits::default(),
        };
        Box::pin(async move { Ok(caps) })
    }

    fn whoami(&self) -> BoxFuture<'_, Result<Option<PrincipalInfo>, ClientError>> {
        Box::pin(async { Ok(None) })
    }

    fn list_vaults(&self) -> BoxFuture<'_, Result<Vec<VaultSummary>, ClientError>> {
        let result = {
            let vaults = self.vaults.read().unwrap_or_else(|e| e.into_inner());
            vaults.values().map(Self::build_summary).collect()
        };
        Box::pin(async move { Ok(result) })
    }

    fn create_vault(
        &self,
        req: CreateVaultRequest,
    ) -> BoxFuture<'_, Result<VaultDetailDto, ClientError>> {
        let result = (|| -> Result<VaultDetailDto, ClientError> {
            let trimmed_name = req.name.trim();
            if trimmed_name.is_empty() || trimmed_name.len() > 128 {
                return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                    "Vault name must be between 1 and 128 characters.",
                )));
            }
            let base = self
                .vaults_root
                .clone()
                .unwrap_or_else(|| self.state_dir.join("vaults"));
            let rel = req.subdir.as_deref().unwrap_or(trimmed_name);
            let target = if Path::new(rel).is_absolute() {
                PathBuf::from(rel)
            } else {
                base.join(rel)
            };
            if target.exists() {
                if !target.is_dir() {
                    return Err(ClientError::from_problem(ProblemDetails::conflict(
                        "Vault destination already exists and is not a directory.",
                    )));
                }
            } else if req.create_if_missing {
                fs::create_dir_all(&target)?;
            } else {
                return Err(ClientError::from_problem(ProblemDetails::not_found(
                    "Vault folder does not exist and create_if_missing is false.",
                )));
            }
            let id = self.register_vault_dir(&target, req.id)?;
            {
                let mut vaults = self.vaults.write().unwrap_or_else(|e| e.into_inner());
                if let Some(rec) = vaults.get_mut(&id) {
                    rec.name = trimmed_name.to_owned();
                }
            }
            let _ = self.save_catalog();
            let vaults = self.vaults.read().unwrap_or_else(|e| e.into_inner());
            let rec = vaults.get(&id).ok_or_else(|| {
                ClientError::from_problem(ProblemDetails::not_found("Vault not found"))
            })?;
            Ok(Self::build_detail(rec))
        })();
        Box::pin(async move { result })
    }

    fn update_vault(
        &self,
        vault_id: &VaultId,
        req: UpdateVaultRequest,
        expected_etag: Option<&str>,
    ) -> BoxFuture<'_, Result<VaultDetailDto, ClientError>> {
        let result = (|| -> Result<VaultDetailDto, ClientError> {
            let mut vaults = self.vaults.write().unwrap_or_else(|e| e.into_inner());
            let rec = vaults.get_mut(vault_id).ok_or_else(|| {
                ClientError::from_problem(ProblemDetails::not_found(format!(
                    "Vault '{vault_id}' not found."
                )))
            })?;
            if let Some(etag) = expected_etag {
                let current_detail = Self::build_detail(rec);
                let normalized = etag.trim().trim_matches('"');
                if normalized != current_detail.etag {
                    return Err(ClientError::from_problem(ProblemDetails::new(
                        rustidian_protocol::ProblemCode::RevisionMismatch,
                        "Vault metadata changed since last read.",
                    )));
                }
            }
            if let Some(name) = req.name {
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    return Err(ClientError::from_problem(ProblemDetails::invalid_request(
                        "Vault name must not be empty.",
                    )));
                }
                rec.name = trimmed.to_owned();
            }
            if let Some(pinned) = req.pinned {
                rec.pinned = pinned;
            }
            let detail = Self::build_detail(rec);
            drop(vaults);
            let _ = self.save_catalog();
            Ok(detail)
        })();
        Box::pin(async move { result })
    }

    fn delete_vault(
        &self,
        vault_id: &VaultId,
        delete_files: bool,
    ) -> BoxFuture<'_, Result<(), ClientError>> {
        let result = (|| -> Result<(), ClientError> {
            let removed = {
                let mut vaults = self.vaults.write().unwrap_or_else(|e| e.into_inner());
                vaults.remove(vault_id)
            };
            let Some(rec) = removed else {
                return Err(ClientError::from_problem(ProblemDetails::not_found(
                    format!("Vault '{vault_id}' not found."),
                )));
            };
            self.assets.unregister_vault(vault_id);
            let _ = self.save_catalog();
            if delete_files && rec.root.exists() {
                fs::remove_dir_all(&rec.root)?;
            }
            Ok(())
        })();
        Box::pin(async move { result })
    }

    fn open_vault(
        &self,
        vault_id: &VaultId,
    ) -> BoxFuture<'_, Result<Box<dyn VaultBackend>, ClientError>> {
        let result = (|| -> Result<Box<dyn VaultBackend>, ClientError> {
            let rec = {
                let vaults = self.vaults.read().unwrap_or_else(|e| e.into_inner());
                vaults.get(vault_id).cloned().ok_or_else(|| {
                    ClientError::from_problem(ProblemDetails::not_found(format!(
                        "Vault '{vault_id}' not found."
                    )))
                })?
            };
            let identity = VaultIdentity {
                id: rec.id.clone(),
                name: rec.name.clone(),
                server_id: self.server_id.clone(),
                capabilities: Self::local_capabilities(),
            };
            let backend = LocalVaultBackend::open(
                identity,
                rec.root,
                self.state_dir.clone(),
                Arc::clone(&self.assets),
            )?;
            Ok(Box::new(backend))
        })();
        Box::pin(async move { result })
    }

    fn profile(&self) -> &dyn ProfileClient {
        &self.profile
    }

    fn account(&self) -> Option<&dyn AccountClient> {
        None
    }

    fn admin(&self) -> Option<&dyn AdminClient> {
        None
    }

    fn assets(&self) -> Arc<dyn AssetProvider> {
        Arc::clone(&self.assets) as Arc<dyn AssetProvider>
    }

    fn resolve_uri(
        &self,
        uri: &str,
        current_vault_id: Option<&VaultId>,
    ) -> BoxFuture<'_, Result<ResolvedAppUri, ClientError>> {
        let uri_owned = uri.to_owned();
        let current = current_vault_id.cloned();
        let result = (|| -> Result<ResolvedAppUri, ClientError> {
            let parsed = url_scheme::parse(&uri_owned).map_err(ClientError::from_local_error)?;
            let scheme = match parsed.scheme {
                url_scheme::Scheme::Obsidian => AppUriScheme::Obsidian,
                url_scheme::Scheme::Rustidian => AppUriScheme::Rustidian,
            };
            let vaults = self.vaults.read().unwrap_or_else(|e| e.into_inner());

            // Match by explicit `path` prefix, `vault` id/name, or `current_vault_id`.
            let (rec, resolved_path) = if let Some(abs_path) = parsed.path.as_deref() {
                let target = Path::new(abs_path);
                let found = vaults.values().find(|v| target.starts_with(&v.root));
                let rec = found.ok_or_else(|| {
                    ClientError::from_problem(ProblemDetails::not_found(format!(
                        "No registered local vault contains '{abs_path}'."
                    )))
                })?;
                let rel = target
                    .strip_prefix(&rec.root)
                    .ok()
                    .and_then(path_to_vault_path);
                (rec.clone(), rel)
            } else {
                let rec = if let Some(wanted) = parsed.vault.as_deref() {
                    vaults
                        .values()
                        .find(|v| v.id.as_str() == wanted || v.name.eq_ignore_ascii_case(wanted))
                        .cloned()
                } else if let Some(cid) = current.as_ref() {
                    vaults.get(cid).cloned()
                } else {
                    vaults.values().next().cloned()
                }
                .ok_or_else(|| {
                    ClientError::from_problem(ProblemDetails::not_found(
                        "No matching local vault found for URI.",
                    ))
                })?;
                let rel = parsed.file.as_deref().and_then(|f| {
                    let normalized = f.trim_start_matches('/');
                    let with_md = if Path::new(normalized).extension().is_none() {
                        format!("{normalized}.md")
                    } else {
                        normalized.to_owned()
                    };
                    VaultPath::new(&with_md)
                        .ok()
                        .or_else(|| VaultPath::new(normalized).ok())
                });
                (rec, rel)
            };

            Ok(ResolvedAppUri {
                scheme,
                action: parsed.action,
                vault_id: rec.id,
                path: resolved_path,
                fragment: parsed.fragment,
            })
        })();
        Box::pin(async move { result })
    }
}

fn derive_vault_id(canonical_root: &Path) -> VaultId {
    let base = canonical_root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "vault".into());
    let slug: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-');
    let prefix = if slug.is_empty() { "vault" } else { slug };
    let digest = sha256_hex(canonical_root.to_string_lossy().as_bytes());
    let id = format!("{prefix}-{}", &digest[..8]);
    VaultId::new(id)
}
