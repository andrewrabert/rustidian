//! Shared `AppState` holding all server subsystems and public accessors for HTTP routes and Stage 4b MCP.

use crate::{
    auth::AuthService, collab::CollabManager, config::ServerConfig, error::ServerError,
    events::EventBroker, locks::LockManager, mcp::session::McpSessionManager,
    presence::PresenceManager, store::ServerStore, vault_engine::VaultRegistry,
};
use std::{sync::Arc, time::Instant};
use tokio::sync::broadcast;

/// Shared server state passed to all Axum handlers and Stage 4b MCP handlers.
pub struct AppState {
    pub config: ServerConfig,
    pub store: Arc<ServerStore>,
    pub auth: Arc<AuthService>,
    pub vaults: Arc<VaultRegistry>,
    pub events: Arc<EventBroker>,
    pub collab: Arc<CollabManager>,
    pub locks: Arc<LockManager>,
    pub presence: Arc<PresenceManager>,
    pub mcp_sessions: Arc<McpSessionManager>,
    pub shutdown_tx: broadcast::Sender<()>,
    pub started_at: Instant,
}

impl AppState {
    /// Initializes every server subsystem from `config` (validating fail-closed startup guards first).
    pub fn initialize(config: ServerConfig) -> Result<Arc<Self>, ServerError> {
        config.validate_startup()?;
        let store = Arc::new(ServerStore::open(&config.state_dir)?);
        let auth = Arc::new(AuthService::new(config.clone(), Arc::clone(&store))?);
        let events = Arc::new(EventBroker::new(config.limits.sse_replay_buffer as usize));
        let locks = Arc::new(LockManager::new(Arc::clone(&events)));
        let presence = Arc::new(PresenceManager::new(Arc::clone(&events)));
        let vaults = Arc::new(VaultRegistry::new(
            config.clone(),
            Arc::clone(&store),
            Arc::clone(&events),
        )?);
        let collab = Arc::new(CollabManager::new(
            config.clone(),
            Arc::clone(&store),
            Arc::clone(&auth),
            Arc::clone(&vaults),
            Arc::clone(&events),
            Arc::clone(&locks),
            Arc::clone(&presence),
        ));

        // Wire external-FS watcher callback directly into `CollabManager::on_external_fs_change`!
        let collab_for_hook = Arc::clone(&collab);
        let rt_handle = tokio::runtime::Handle::try_current().ok();
        vaults.restart_watchers_with_hook(Arc::new(move |vault_id, path| {
            let mgr = Arc::clone(&collab_for_hook);
            if let Some(handle) = rt_handle.as_ref() {
                handle.spawn(async move {
                    mgr.on_external_fs_change(vault_id, path).await;
                });
            }
        }));

        let (shutdown_tx, _) = broadcast::channel(16);
        let mcp_sessions = Arc::new(McpSessionManager::new());

        Ok(Arc::new(Self {
            config,
            store,
            auth,
            vaults,
            events,
            collab,
            locks,
            presence,
            mcp_sessions,
            shutdown_tx,
            started_at: Instant::now(),
        }))
    }

    // --- Public accessors for Stage 4b MCP integration ---

    #[must_use]
    pub fn config(&self) -> &ServerConfig {
        &self.config
    }

    #[must_use]
    pub fn store(&self) -> &Arc<ServerStore> {
        &self.store
    }

    #[must_use]
    pub fn auth(&self) -> &Arc<AuthService> {
        &self.auth
    }

    #[must_use]
    pub fn vaults(&self) -> &Arc<VaultRegistry> {
        &self.vaults
    }

    #[must_use]
    pub fn events(&self) -> &Arc<EventBroker> {
        &self.events
    }

    #[must_use]
    pub fn collab(&self) -> &Arc<CollabManager> {
        &self.collab
    }

    #[must_use]
    pub fn locks(&self) -> &Arc<LockManager> {
        &self.locks
    }

    #[must_use]
    pub fn presence(&self) -> &Arc<PresenceManager> {
        &self.presence
    }

    #[must_use]
    pub fn mcp_sessions(&self) -> &Arc<McpSessionManager> {
        &self.mcp_sessions
    }

    #[must_use]
    pub fn started_at(&self) -> Instant {
        self.started_at
    }
}
