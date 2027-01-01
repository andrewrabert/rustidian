//! MCP session runtime backed by `rmcp::transport::streamable_http_server::session::local::LocalSessionManager`,
//! caller-ownership binding (`(user_id, client_id)`), and canonical 23-event notification mapping.

use crate::auth::AuthContext;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rustidian_protocol::{AuthMode, EventEnvelope, ServerEvent, UserId};
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

/// Ownership tuple bound to every Streamable HTTP `Mcp-Session-Id` when auth is enabled.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SessionOwner {
    user_id: UserId,
    client_id: Option<String>,
}

/// Shared MCP transport runtime held on `AppState`.
pub struct McpSessionManager {
    local_sessions: Arc<LocalSessionManager>,
    owners: RwLock<HashMap<String, SessionOwner>>,
}

impl Default for McpSessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl McpSessionManager {
    #[must_use]
    pub fn new() -> Self {
        Self {
            local_sessions: Arc::new(LocalSessionManager::default()),
            owners: RwLock::new(HashMap::new()),
        }
    }

    /// Returns the shared `rmcp` `LocalSessionManager` used by `StreamableHttpService`.
    #[must_use]
    pub fn rmcp_session_manager(&self) -> Arc<LocalSessionManager> {
        Arc::clone(&self.local_sessions)
    }

    /// Records the authenticated owner of a newly created `Mcp-Session-Id`.
    pub fn bind_session_owner(&self, session_id: String, ctx: &AuthContext) {
        self.owners
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                session_id,
                SessionOwner {
                    user_id: ctx.user_id.clone(),
                    client_id: ctx.client_id.clone(),
                },
            );
    }

    /// Verifies that `ctx` owns `session_id` when authentication is enabled.
    ///
    /// Returns `true` if auth is disabled, session is unknown (allowing `rmcp` to return `404`),
    /// or the owner matches; returns `false` (`403 Forbidden`) on cross-caller mismatch.
    #[must_use]
    pub fn is_session_owner_allowed(
        &self,
        session_id: &str,
        ctx: &AuthContext,
        auth_mode: AuthMode,
    ) -> bool {
        if auth_mode == AuthMode::None {
            return true;
        }
        let guard = self.owners.read().unwrap_or_else(|e| e.into_inner());
        let Some(owner) = guard.get(session_id) else {
            return true;
        };
        owner.user_id == ctx.user_id && owner.client_id == ctx.client_id
    }

    /// Removes the owner entry after `DELETE /mcp`.
    pub fn remove_session_owner(&self, session_id: &str) {
        self.owners
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
    }
}

/// Result of translating one of the 23 canonical `ServerEvent` variants into MCP notifications.
#[derive(Debug, Default)]
pub struct MappedMcpNotifications {
    pub updated_uris: Vec<String>,
    pub resources_list_changed: bool,
    pub tools_list_changed: bool,
    pub clear_recovery_prefix: bool,
    pub vault_scoped: bool,
}

/// Canonical 23-event mapper aligned with `docs/specs/api/mcp-contract.json`
/// `subscriptions_and_notifications.server_event_mappings`.
#[must_use]
pub fn map_server_event_to_mcp(env: &EventEnvelope) -> MappedMcpNotifications {
    let vid = env.vault_id.as_str();
    let mut out = MappedMcpNotifications {
        vault_scoped: true,
        ..Default::default()
    };

    match &env.event {
        ServerEvent::NoteUpserted { path, .. } => {
            let p = path.as_str();
            out.updated_uris = vec![
                format!("rustidian://vault/{vid}/note/{p}"),
                format!("rustidian://vault/{vid}/note/{p}/properties"),
                format!("rustidian://vault/{vid}/note/{p}/outline"),
                format!("rustidian://vault/{vid}/note/{p}/backlinks"),
                format!("rustidian://vault/{vid}/tree"),
                format!("rustidian://vault/{vid}/graph"),
            ];
            out.resources_list_changed = true;
        }
        ServerEvent::NoteDeleted { path } => {
            let p = path.as_str();
            out.updated_uris = vec![
                format!("rustidian://vault/{vid}/note/{p}"),
                format!("rustidian://vault/{vid}/tree"),
                format!("rustidian://vault/{vid}/graph"),
                format!("rustidian://vault/{vid}/trash"),
            ];
            out.resources_list_changed = true;
        }
        ServerEvent::NoteRenamed { from, to, .. } => {
            out.updated_uris = vec![
                format!("rustidian://vault/{vid}/note/{}", from.as_str()),
                format!("rustidian://vault/{vid}/note/{}", to.as_str()),
                format!("rustidian://vault/{vid}/tree"),
                format!("rustidian://vault/{vid}/graph"),
                format!("rustidian://vault/{vid}/bookmarks"),
            ];
            out.resources_list_changed = true;
        }
        ServerEvent::AttachmentUpserted { path, .. } => {
            let p = path.as_str();
            out.updated_uris = vec![
                format!("rustidian://vault/{vid}/attachment/{p}"),
                format!("rustidian://vault/{vid}/tree"),
                format!("rustidian://vault/{vid}/graph"),
            ];
            out.resources_list_changed = true;
        }
        ServerEvent::AttachmentDeleted { path } => {
            let p = path.as_str();
            out.updated_uris = vec![
                format!("rustidian://vault/{vid}/attachment/{p}"),
                format!("rustidian://vault/{vid}/tree"),
                format!("rustidian://vault/{vid}/graph"),
                format!("rustidian://vault/{vid}/trash"),
            ];
            out.resources_list_changed = true;
        }
        ServerEvent::FolderCreated { .. } => {
            out.updated_uris = vec![format!("rustidian://vault/{vid}/tree")];
            out.resources_list_changed = true;
        }
        ServerEvent::FolderDeleted { .. } => {
            out.updated_uris = vec![
                format!("rustidian://vault/{vid}/tree"),
                format!("rustidian://vault/{vid}/trash"),
            ];
            out.resources_list_changed = true;
        }
        ServerEvent::TrashChanged => {
            out.updated_uris = vec![
                format!("rustidian://vault/{vid}/trash"),
                format!("rustidian://vault/{vid}/tree"),
            ];
        }
        ServerEvent::ConfigChanged => {
            out.updated_uris = vec![
                format!("rustidian://vault/{vid}/bookmarks"),
                format!("rustidian://vault/{vid}/workspaces"),
                format!("rustidian://vault/{vid}/tree"),
            ];
        }
        ServerEvent::VaultReindexed | ServerEvent::VaultResyncRequired { .. } => {
            out.updated_uris = vec![
                "rustidian://vaults".to_owned(),
                format!("rustidian://vault/{vid}/tree"),
                format!("rustidian://vault/{vid}/graph"),
            ];
            out.resources_list_changed = true;
        }
        ServerEvent::RecoverySnapshotRecorded { path, .. } => {
            out.updated_uris = vec![format!(
                "rustidian://vault/{vid}/recovery/{}",
                path.as_str()
            )];
        }
        ServerEvent::RecoveryCleared => {
            out.clear_recovery_prefix = true;
        }
        ServerEvent::BookmarksUpdated => {
            out.updated_uris = vec![format!("rustidian://vault/{vid}/bookmarks")];
        }
        ServerEvent::WorkspacesUpdated => {
            out.updated_uris = vec![format!("rustidian://vault/{vid}/workspaces")];
        }
        ServerEvent::ExplorerOrderUpdated | ServerEvent::TableLayoutsUpdated => {
            out.updated_uris = vec![format!("rustidian://vault/{vid}/tree")];
        }
        ServerEvent::ProfileUpdated => {
            out.vault_scoped = false;
            out.updated_uris = vec![
                "rustidian://profile/home-note".to_owned(),
                "rustidian://profile/preferences".to_owned(),
            ];
        }
        ServerEvent::AuthPermissionsChanged => {
            out.vault_scoped = false;
            out.tools_list_changed = true;
            out.resources_list_changed = true;
            out.updated_uris = vec![
                "rustidian://account/me".to_owned(),
                "rustidian://vaults".to_owned(),
                "rustidian://server/capabilities".to_owned(),
            ];
        }
        ServerEvent::CollabSessionStarted { .. } | ServerEvent::CollabSessionEnded { .. } => {
            out.updated_uris = vec![format!("rustidian://vault/{vid}/collab/sessions")];
        }
        ServerEvent::CollabPresenceChanged { .. } => {
            out.updated_uris = vec![format!("rustidian://vault/{vid}/presence")];
        }
        ServerEvent::LockChanged { .. } => {
            out.updated_uris = vec![format!("rustidian://vault/{vid}/locks")];
        }
        ServerEvent::Heartbeat => {
            out.vault_scoped = false;
        }
    }

    out
}
