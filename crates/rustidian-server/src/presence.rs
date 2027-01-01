//! Ephemeral in-RAM vault presence registry (never persisted to disk or vault folders).

use crate::events::EventBroker;
use chrono::{Duration, Utc};
use rustidian_protocol::{
    CollabClientKind, PresenceEntry, ServerEvent, SetPresenceRequest, UserId, VaultId, VaultPath,
};
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

pub const DEFAULT_PRESENCE_TTL_SECONDS: u32 = 30;
pub const MAX_PRESENCE_TTL_SECONDS: u32 = 120;

/// Ephemeral in-RAM presence manager shared by HTTP `/presence` and WS collab rooms.
pub struct PresenceManager {
    entries: RwLock<HashMap<(VaultId, String), PresenceEntry>>,
    events: Arc<EventBroker>,
}

impl PresenceManager {
    #[must_use]
    pub fn new(events: Arc<EventBroker>) -> Self {
        Self {
            entries: RwLock::new(HashMap::new()),
            events,
        }
    }

    /// Reaps expired presence entries.
    pub fn reap_expired(&self) {
        let now = Utc::now();
        let mut map = self.entries.write().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, entry| entry.expires_at > now);
    }

    /// Lists active presence entries in `vault_id`, optionally filtered by `path`.
    #[must_use]
    pub fn list(
        &self,
        vault_id: &VaultId,
        path: Option<&VaultPath>,
        show_agent_presence: bool,
    ) -> Vec<PresenceEntry> {
        self.reap_expired();
        let map = self.entries.read().unwrap_or_else(|e| e.into_inner());
        map.iter()
            .filter(|((vid, _), entry)| {
                vid == vault_id
                    && path.is_none_or(|p| entry.path.as_ref() == Some(p))
                    && (show_agent_presence
                        || !matches!(
                            entry.client_kind,
                            CollabClientKind::Mcp | CollabClientKind::Cli | CollabClientKind::Http
                        ))
            })
            .map(|(_, entry)| entry.clone())
            .collect()
    }

    /// Publishes or refreshes an HTTP/MCP/CLI presence entry.
    pub fn upsert_http(
        &self,
        vault_id: &VaultId,
        session_key: String,
        user_id: UserId,
        display_name: String,
        req: &SetPresenceRequest,
        show_agent_presence: bool,
    ) {
        let ttl = req
            .ttl_seconds
            .unwrap_or(DEFAULT_PRESENCE_TTL_SECONDS)
            .clamp(5, MAX_PRESENCE_TTL_SECONDS);
        let now = Utc::now();
        let color_slot = deterministic_color_slot(user_id.as_str());
        let entry = PresenceEntry {
            session_id: session_key.clone(),
            user_id,
            display_name,
            client_kind: req.client_kind.unwrap_or(CollabClientKind::Http),
            color_slot,
            path: req.path.clone(),
            mode: req.mode.clone(),
            activity_label: req.activity_label.clone(),
            section: req.section.clone(),
            updated_at: now,
            expires_at: now + Duration::seconds(i64::from(ttl)),
        };
        let path_for_event = entry.path.clone();
        {
            let mut map = self.entries.write().unwrap_or_else(|e| e.into_inner());
            map.insert((vault_id.clone(), session_key), entry);
        }
        if let Some(p) = path_for_event {
            let participants = self.list(vault_id, Some(&p), show_agent_presence);
            self.events.publish(
                vault_id,
                0,
                ServerEvent::CollabPresenceChanged {
                    path: p,
                    participants,
                },
                None,
            );
        }
    }

    /// Inserts or updates a presence entry driven by a live WS collab subscription.
    pub fn upsert_ws_entry(&self, vault_id: &VaultId, entry: PresenceEntry) {
        let path_for_event = entry.path.clone();
        {
            let mut map = self.entries.write().unwrap_or_else(|e| e.into_inner());
            map.insert((vault_id.clone(), entry.session_id.clone()), entry);
        }
        if let Some(p) = path_for_event {
            let participants = self.list(vault_id, Some(&p), true);
            self.events.publish(
                vault_id,
                0,
                ServerEvent::CollabPresenceChanged {
                    path: p,
                    participants,
                },
                None,
            );
        }
    }

    /// Removes all presence entries for a disconnected WS session.
    pub fn remove_session(&self, vault_id: &VaultId, session_id: &str) {
        let removed_path = {
            let mut map = self.entries.write().unwrap_or_else(|e| e.into_inner());
            map.remove(&(vault_id.clone(), session_id.to_owned()))
                .and_then(|e| e.path)
        };
        if let Some(p) = removed_path {
            let participants = self.list(vault_id, Some(&p), true);
            self.events.publish(
                vault_id,
                0,
                ServerEvent::CollabPresenceChanged {
                    path: p,
                    participants,
                },
                None,
            );
        }
    }
}

/// Deterministic color slot `0..8` derived from a user ID.
#[must_use]
pub fn deterministic_color_slot(user_id: &str) -> u8 {
    let mut hash: u32 = 2166136261;
    for b in user_id.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(16777619);
    }
    (hash % 8) as u8
}
