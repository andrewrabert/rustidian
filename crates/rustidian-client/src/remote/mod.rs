//! Mode 2 (Local Daemon) & Mode 3 (Remote Server) [`ServerClient`] implementation.

pub mod account;
pub mod admin;
pub mod assets;
pub mod cache;
pub mod collab;
pub mod history;
pub mod http;
pub mod profile;
pub mod runtime;
pub mod sse;
pub mod vault;

pub use runtime::sleep;

use crate::{
    credentials::CredentialStore,
    error::ClientError,
    remote::{
        account::RemoteAccountClient,
        admin::RemoteAdminClient,
        assets::RemoteAssetProvider,
        cache::BoundedReadCache,
        http::{HttpTransport, append_query, encode_path_segment},
        profile::RemoteProfileClient,
        runtime::TaskSpawner,
        vault::RemoteVaultBackend,
    },
    traits::{
        AccountClient, AdminClient, AssetProvider, BoxFuture, ProfileClient, ServerClient,
        VaultBackend,
    },
};
use ::http::Method;
use rustidian_protocol::{
    AuthMode, CreateVaultRequest, HealthResponse, PrincipalInfo, ResolveUriRequest, ResolvedAppUri,
    ServerCapabilities, ServerId, UpdateVaultRequest, UserProfileDto, VaultCapabilities,
    VaultDetailDto, VaultId, VaultIdentity, VaultPermission, VaultSummary,
};
use serde::Deserialize;
use std::{
    path::PathBuf,
    sync::{Arc, RwLock},
};

#[derive(Deserialize)]
struct ItemsWrapper<T> {
    items: Vec<T>,
}

/// Configuration for constructing a [`RemoteClient`].
#[derive(Clone)]
pub struct RemoteClientConfig {
    pub server_id: ServerId,
    pub url: String,
    pub allow_insecure_http: bool,
    pub credentials: Arc<dyn CredentialStore>,
    /// Optional local directory for permission-restricted offline collab WAL (`0600`).
    pub wal_base_dir: Option<PathBuf>,
    /// Bounded read cache capacity in bytes (defaults to 256 MiB).
    pub cache_capacity_bytes: usize,
}

impl RemoteClientConfig {
    #[must_use]
    pub fn new(
        server_id: ServerId,
        url: impl Into<String>,
        credentials: Arc<dyn CredentialStore>,
    ) -> Self {
        Self {
            server_id,
            url: url.into(),
            allow_insecure_http: false,
            credentials,
            wal_base_dir: None,
            cache_capacity_bytes: cache::DEFAULT_CACHE_CAPACITY_BYTES,
        }
    }
}

/// Remote / Local Daemon implementation of [`ServerClient`].
pub struct RemoteClient {
    http: HttpTransport,
    #[cfg(not(target_arch = "wasm32"))]
    _owned_runtime: Option<tokio::runtime::Runtime>,
    runtime: TaskSpawner,
    wal_base_dir: Option<PathBuf>,
    cache: Arc<BoundedReadCache>,
    profile: RemoteProfileClient,
    account: RemoteAccountClient,
    admin: RemoteAdminClient,
    assets: Arc<RemoteAssetProvider>,
    cached_caps: RwLock<Option<ServerCapabilities>>,
    cached_principal: RwLock<Option<PrincipalInfo>>,
}

impl RemoteClient {
    /// Connects to a remote server or local daemon, reusing the ambient Tokio runtime
    /// if already inside one or creating a lightweight internal runtime otherwise.
    pub fn new(config: RemoteClientConfig) -> Result<Self, ClientError> {
        let http = HttpTransport::new(
            config.server_id,
            &config.url,
            config.allow_insecure_http,
            config.credentials,
        )?;
        #[cfg(not(target_arch = "wasm32"))]
        let (owned_runtime, spawner) = match tokio::runtime::Handle::try_current() {
            Ok(h) => (None, TaskSpawner::from_handle(h)),
            Err(_) => {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .thread_name("rustidian-remote")
                    .build()
                    .map_err(|e| {
                        ClientError::Transport(format!("failed to create runtime: {e}"))
                    })?;
                let h = rt.handle().clone();
                (Some(rt), TaskSpawner::from_handle(h))
            }
        };
        #[cfg(target_arch = "wasm32")]
        let spawner = TaskSpawner::new_wasm();
        let cache = Arc::new(BoundedReadCache::new(config.cache_capacity_bytes));
        let profile = RemoteProfileClient::new(http.clone());
        let account = RemoteAccountClient::new(http.clone());
        let admin = RemoteAdminClient::new(http.clone());
        let assets = Arc::new(RemoteAssetProvider::new(
            http.clone(),
            spawner.clone(),
            Arc::clone(&cache),
        ));

        Ok(Self {
            http,
            #[cfg(not(target_arch = "wasm32"))]
            _owned_runtime: owned_runtime,
            runtime: spawner,
            wal_base_dir: config.wal_base_dir,
            cache,
            profile,
            account,
            admin,
            assets,
            cached_caps: RwLock::new(None),
            cached_principal: RwLock::new(None),
        })
    }

    #[must_use]
    pub fn transport(&self) -> &HttpTransport {
        &self.http
    }

    /// Probes `/v1/capabilities` and `/v1/me` (when auth is enabled) to populate
    /// cached capability and role/scope gates for `account()` and `admin()`.
    pub async fn refresh_session_metadata(&self) -> Result<ServerCapabilities, ClientError> {
        let caps = self.capabilities().await?;
        if caps.auth_mode != AuthMode::None {
            let _ = self.whoami().await;
        }
        Ok(caps)
    }

    fn build_vault_capabilities(
        caps: Option<&ServerCapabilities>,
        detail: &VaultDetailDto,
        principal: Option<&PrincipalInfo>,
    ) -> VaultCapabilities {
        let auth_mode = caps.map_or(AuthMode::None, |c| c.auth_mode);
        let realtime_collab = caps.is_some_and(|c| c.features.realtime_collab);
        let can_write = detail.summary.permission.can_write();
        let can_admin =
            detail.summary.permission.can_admin() || principal.is_some_and(|p| p.role.is_admin());
        VaultCapabilities {
            guest_files: false,
            reveal_in_file_manager: false,
            local_trash_restore: false,
            external_html_browser: false,
            native_plugins: !cfg!(any(target_os = "android", target_arch = "wasm32")),
            elsewhere_scan: false,
            multi_user: auth_mode != AuthMode::None,
            auth_mode,
            realtime_events: caps.is_none_or(|c| c.features.sse_events),
            realtime_collab,
            advisory_locks: true,
            recovery_history: caps.is_none_or(|c| c.features.file_recovery),
            can_write,
            can_admin,
        }
    }
}

impl ServerClient for RemoteClient {
    fn server_id(&self) -> &ServerId {
        self.http.server_id()
    }

    fn health(&self) -> BoxFuture<'_, Result<HealthResponse, ClientError>> {
        Box::pin(async move { self.http.get_json("/v1/health").await })
    }

    fn capabilities(&self) -> BoxFuture<'_, Result<ServerCapabilities, ClientError>> {
        Box::pin(async move {
            let caps: ServerCapabilities = self.http.get_json("/v1/capabilities").await?;
            *self.cached_caps.write().unwrap_or_else(|e| e.into_inner()) = Some(caps.clone());
            Ok(caps)
        })
    }

    fn whoami(&self) -> BoxFuture<'_, Result<Option<PrincipalInfo>, ClientError>> {
        Box::pin(async move {
            match self.http.get_json::<UserProfileDto>("/v1/me").await {
                Ok(profile) => {
                    let info = PrincipalInfo {
                        user_id: profile.id,
                        username: profile.username,
                        display_name: profile.display_name,
                        email: profile.email,
                        role: profile.role,
                        auth_mode: profile.auth_mode,
                        scopes: profile.scopes,
                        vault_permissions: profile.vault_permissions,
                    };
                    *self
                        .cached_principal
                        .write()
                        .unwrap_or_else(|e| e.into_inner()) = Some(info.clone());
                    Ok(Some(info))
                }
                Err(err) if err.is_capability_unsupported() => {
                    *self
                        .cached_principal
                        .write()
                        .unwrap_or_else(|e| e.into_inner()) = None;
                    Ok(None)
                }
                Err(err) => Err(err),
            }
        })
    }

    fn list_vaults(&self) -> BoxFuture<'_, Result<Vec<VaultSummary>, ClientError>> {
        Box::pin(async move {
            let resp = self
                .http
                .send_raw(Method::GET, "/v1/vaults", &[], None, None)
                .await?;
            if let Ok(list) = serde_json::from_slice::<Vec<VaultSummary>>(&resp.body) {
                return Ok(list);
            }
            let wrapped: ItemsWrapper<VaultSummary> = serde_json::from_slice(&resp.body)?;
            Ok(wrapped.items)
        })
    }

    fn create_vault(
        &self,
        req: CreateVaultRequest,
    ) -> BoxFuture<'_, Result<VaultDetailDto, ClientError>> {
        Box::pin(async move { self.http.post_json("/v1/vaults", &req).await })
    }

    fn update_vault(
        &self,
        vault_id: &VaultId,
        req: UpdateVaultRequest,
        expected_etag: Option<&str>,
    ) -> BoxFuture<'_, Result<VaultDetailDto, ClientError>> {
        let url = format!("/v1/vaults/{}", encode_path_segment(vault_id.as_str()));
        let mut headers = Vec::new();
        if let Some(etag) = expected_etag {
            let val = if etag.starts_with('"') {
                etag.to_owned()
            } else {
                format!("\"{etag}\"")
            };
            headers.push(("If-Match".to_owned(), val));
        }
        Box::pin(async move { self.http.patch_json(&url, &headers, &req).await })
    }

    fn delete_vault(
        &self,
        vault_id: &VaultId,
        delete_files: bool,
    ) -> BoxFuture<'_, Result<(), ClientError>> {
        let base = format!("/v1/vaults/{}", encode_path_segment(vault_id.as_str()));
        let mut params = Vec::new();
        if delete_files {
            params.push(("delete_files", "true".to_owned()));
        }
        let url = append_query(&base, &params);
        Box::pin(async move { self.http.delete_empty(&url).await })
    }

    fn open_vault(
        &self,
        vault_id: &VaultId,
    ) -> BoxFuture<'_, Result<Box<dyn VaultBackend>, ClientError>> {
        let vid = vault_id.clone();
        Box::pin(async move {
            let cached = self
                .cached_caps
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let caps = match cached {
                Some(c) => Some(c),
                None => self.capabilities().await.ok(),
            };
            let url = format!("/v1/vaults/{}", encode_path_segment(vid.as_str()));
            let detail: VaultDetailDto = self.http.get_json(&url).await?;
            let principal = self
                .cached_principal
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();

            let mut capabilities =
                Self::build_vault_capabilities(caps.as_ref(), &detail, principal.as_ref());
            if detail.summary.permission == VaultPermission::None
                && caps.as_ref().is_some_and(|c| c.auth_mode == AuthMode::None)
            {
                capabilities.can_write = true;
                capabilities.can_admin = true;
            }

            let identity = VaultIdentity {
                id: detail.summary.id.clone(),
                name: detail.summary.name.clone(),
                server_id: self.http.server_id().clone(),
                capabilities,
            };
            let wal_dir = self
                .wal_base_dir
                .as_ref()
                .map(|base| base.join(self.http.server_id().as_str()).join(vid.as_str()));
            let backend = RemoteVaultBackend::new(
                identity,
                self.http.clone(),
                self.runtime.clone(),
                Arc::clone(&self.cache),
                wal_dir,
            );
            Ok(Box::new(backend) as Box<dyn VaultBackend>)
        })
    }

    fn profile(&self) -> &dyn ProfileClient {
        &self.profile
    }

    fn account(&self) -> Option<&dyn AccountClient> {
        let caps = self.cached_caps.read().unwrap_or_else(|e| e.into_inner());
        if caps.as_ref().is_some_and(|c| c.auth_mode == AuthMode::None) {
            return None;
        }
        Some(&self.account)
    }

    fn admin(&self) -> Option<&dyn AdminClient> {
        let caps = self.cached_caps.read().unwrap_or_else(|e| e.into_inner());
        if caps.as_ref().is_some_and(|c| c.auth_mode == AuthMode::None) {
            return None;
        }
        let principal = self
            .cached_principal
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(p) = principal.as_ref()
            && !p.role.is_admin()
        {
            return None;
        }
        Some(&self.admin)
    }

    fn assets(&self) -> Arc<dyn AssetProvider> {
        Arc::clone(&self.assets) as Arc<dyn AssetProvider>
    }

    fn resolve_uri(
        &self,
        uri: &str,
        current_vault_id: Option<&VaultId>,
    ) -> BoxFuture<'_, Result<ResolvedAppUri, ClientError>> {
        let body = ResolveUriRequest {
            uri: uri.to_owned(),
            current_vault_id: current_vault_id.cloned(),
        };
        Box::pin(async move { self.http.post_json("/v1/uri/resolve", &body).await })
    }
}
