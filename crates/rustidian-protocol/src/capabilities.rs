//! Server discovery, health, capability negotiation, and identity types.

use crate::ids::{AuthMode, OAuthScope, ServerId, ServerRole, UserId, VaultId, VaultPermission};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Health status reported by `GET /v1/health`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    Ok,
    Degraded,
}

/// Liveness and readiness probe response (`GET /v1/health`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: HealthStatus,
    pub uptime_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<DateTime<Utc>>,
}

/// Server discovery and limits contract (`GET /v1/capabilities`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerCapabilities {
    pub version: String,
    pub api_version: String,
    pub auth_mode: AuthMode,
    #[serde(default)]
    pub issuer: Option<String>,
    pub mcp_protocol_versions: Vec<String>,
    pub features: ServerFeatures,
    pub limits: ServerLimits,
}

/// Runtime feature flags advertised by `GET /v1/capabilities`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerFeatures {
    pub oauth_dcr: bool,
    pub oauth_cimd: bool,
    pub sse_events: bool,
    pub realtime_collab: bool,
    pub file_recovery: bool,
    pub dataview_table: bool,
    pub excalidraw: bool,
    pub html_import: bool,
    pub paged_large_files: bool,
}

/// Byte, pagination, replay, and collaboration limits advertised by `GET /v1/capabilities`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerLimits {
    pub max_note_bytes: u64,
    pub max_attachment_bytes: u64,
    pub paged_threshold_bytes: u64,
    pub default_page_bytes: u64,
    pub max_list_limit: u32,
    pub sse_replay_buffer: u32,
    pub max_collab_editors_per_note: u32,
    pub collab_flush_debounce_ms: u32,
    pub max_collab_update_bytes: u64,
}

impl Default for ServerLimits {
    fn default() -> Self {
        Self {
            max_note_bytes: 33_554_432,        // 32 MiB
            max_attachment_bytes: 104_857_600, // 100 MiB
            paged_threshold_bytes: 262_144,    // 256 KiB
            default_page_bytes: 16_384,        // 16 KiB
            max_list_limit: 500,
            sse_replay_buffer: 2_048,
            max_collab_editors_per_note: 32,
            collab_flush_debounce_ms: 1_500,
            max_collab_update_bytes: 1_048_576, // 1 MiB
        }
    }
}

/// Capability flags governing UI actions for an open vault without backend branching.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultCapabilities {
    /// Opening files outside the vault as guest tabs (local desktop only).
    pub guest_files: bool,
    /// Revealing a file/folder in the OS file manager (local desktop only).
    pub reveal_in_file_manager: bool,
    /// Restoring deleted items from OS Trash (local) vs server trash.
    pub local_trash_restore: bool,
    /// Opening standalone `.html` files directly in the local browser without temp staging.
    pub external_html_browser: bool,
    /// Running local native child-process plugins (Drawboard, Sidebar SDK).
    pub native_plugins: bool,
    /// Scanning the local home directory (`elsewhere`) in Quick Open.
    pub elsewhere_scan: bool,
    /// Server supports multiple users, roles, and per-vault ACL grants.
    pub multi_user: bool,
    /// Authentication mode enforced by the server.
    pub auth_mode: AuthMode,
    /// Real-time change events (local `notify` or remote SSE).
    pub realtime_events: bool,
    /// Real-time collaborative editing is active for this vault (`false` in Mode 1 Local Embedded).
    pub realtime_collab: bool,
    /// Advisory lease locks for binary attachments & non-CRDT files (`false` in Mode 1 Local Embedded).
    pub advisory_locks: bool,
    /// File recovery version history is available for this vault.
    pub recovery_history: bool,
    /// Current principal's effective write permission on this vault.
    pub can_write: bool,
    /// Current principal can manage vault ACLs / server admin endpoints.
    pub can_admin: bool,
}

impl VaultCapabilities {
    /// Default capability set for Mode 1 (Local Embedded) on desktop.
    #[must_use]
    pub const fn local_desktop() -> Self {
        Self {
            guest_files: true,
            reveal_in_file_manager: true,
            local_trash_restore: true,
            external_html_browser: true,
            native_plugins: true,
            elsewhere_scan: true,
            multi_user: false,
            auth_mode: AuthMode::None,
            realtime_events: true,
            realtime_collab: false,
            advisory_locks: false,
            recovery_history: true,
            can_write: true,
            can_admin: true,
        }
    }

    /// Default capability set for Mode 1 (Local Embedded) on Android.
    #[must_use]
    pub const fn local_android() -> Self {
        Self {
            guest_files: false,
            reveal_in_file_manager: false,
            local_trash_restore: false,
            external_html_browser: false,
            native_plugins: false,
            elsewhere_scan: false,
            multi_user: false,
            auth_mode: AuthMode::None,
            realtime_events: true,
            realtime_collab: false,
            advisory_locks: false,
            recovery_history: true,
            can_write: true,
            can_admin: true,
        }
    }
}

/// Stable vault identity replacing `&vault.root` as cache, undo, session, and workspace key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultIdentity {
    pub id: VaultId,
    pub name: String,
    pub server_id: ServerId,
    pub capabilities: VaultCapabilities,
}

/// Effective identity and authorization summary for the authenticated caller.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrincipalInfo {
    pub user_id: UserId,
    pub username: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub role: ServerRole,
    pub auth_mode: AuthMode,
    pub scopes: Vec<OAuthScope>,
    pub vault_permissions: BTreeMap<VaultId, VaultPermission>,
}
