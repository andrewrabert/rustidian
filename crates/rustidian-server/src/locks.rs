//! Renewable advisory lease lock manager for binary attachments and non-CRDT files.

use crate::events::EventBroker;
use chrono::{Duration, Utc};
use rustidian_protocol::{
    AcquireLockRequest, AdvisoryLock, CollabClientKind, LockChangeAction, LockedResourceInfo,
    ProblemDetails, ServerEvent, UserId, VaultId, VaultPath,
};
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};
use uuid::Uuid;

pub const DEFAULT_LOCK_TTL_SECONDS: u32 = 120;
pub const MIN_LOCK_TTL_SECONDS: u32 = 15;
pub const MAX_LOCK_TTL_SECONDS: u32 = 600;

/// Result of acquiring or renewing an advisory lease lock.
#[derive(Clone, Debug)]
pub struct LockAcquireOutcome {
    pub lock: AdvisoryLock,
    pub created: bool,
    pub forced_previous_owner: Option<UserId>,
}

/// Result of releasing an advisory lease lock.
#[derive(Clone, Debug)]
pub struct LockReleaseOutcome {
    pub forced: bool,
    pub released_lock: Option<AdvisoryLock>,
}

/// Thread-safe in-memory advisory lease lock registry.
pub struct LockManager {
    locks: RwLock<HashMap<(VaultId, VaultPath), AdvisoryLock>>,
    events: Arc<EventBroker>,
}

impl LockManager {
    #[must_use]
    pub fn new(events: Arc<EventBroker>) -> Self {
        Self {
            locks: RwLock::new(HashMap::new()),
            events,
        }
    }

    /// Reaps expired leases and emits `lock.changed(action="expired")`.
    pub fn reap_expired(&self) {
        let now = Utc::now();
        let mut expired = Vec::new();
        {
            let mut map = self.locks.write().unwrap_or_else(|e| e.into_inner());
            map.retain(|_, lock| {
                if lock.expires_at <= now {
                    expired.push(lock.clone());
                    false
                } else {
                    true
                }
            });
        }
        for lock in expired {
            let vid = lock.vault_id.clone();
            let path = lock.path.clone();
            self.events.publish(
                &vid,
                0,
                ServerEvent::LockChanged {
                    path,
                    action: LockChangeAction::Expired,
                    lock: Some(lock),
                },
                None,
            );
        }
    }

    /// Lists all active locks in `vault_id`, optionally filtered by `prefix`.
    #[must_use]
    pub fn list(&self, vault_id: &VaultId, prefix: Option<&VaultPath>) -> Vec<AdvisoryLock> {
        self.reap_expired();
        let map = self.locks.read().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<AdvisoryLock> = map
            .values()
            .filter(|lock| &lock.vault_id == vault_id)
            .filter(|lock| match prefix {
                Some(p) if !p.is_root() => {
                    lock.path == *p || lock.path.as_str().starts_with(&format!("{}/", p.as_str()))
                }
                _ => true,
            })
            .cloned()
            .collect();
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out
    }

    /// Returns the active lock on `(vault_id, path)`, if any.
    #[must_use]
    pub fn get(&self, vault_id: &VaultId, path: &VaultPath) -> Option<AdvisoryLock> {
        self.reap_expired();
        self.locks
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(vault_id.clone(), path.clone()))
            .cloned()
    }

    /// Enforces advisory locks on write/rename/move/trash paths.
    /// Checks exact path AND any locked descendant if `path` is a folder prefix.
    pub fn check_write_allowed(
        &self,
        vault_id: &VaultId,
        path: &VaultPath,
        supplied_lock_id: Option<&str>,
    ) -> Result<(), Box<ProblemDetails>> {
        self.reap_expired();
        let map = self.locks.read().unwrap_or_else(|e| e.into_inner());
        let prefix = format!("{}/", path.as_str());
        for lock in map.values() {
            if &lock.vault_id != vault_id {
                continue;
            }
            let matches = lock.path == *path || lock.path.as_str().starts_with(&prefix);
            if matches {
                let allowed = supplied_lock_id.is_some_and(|lid| lid == lock.lock_id);
                if !allowed {
                    return Err(Box::new(build_locked_problem(lock)));
                }
            }
        }
        Ok(())
    }

    /// Acquires or renews an advisory lease lock.
    #[allow(clippy::too_many_arguments)]
    pub fn acquire(
        &self,
        vault_id: &VaultId,
        path: &VaultPath,
        user_id: &UserId,
        display_name: &str,
        client_kind: CollabClientKind,
        req: &AcquireLockRequest,
        can_force: bool,
    ) -> Result<LockAcquireOutcome, Box<ProblemDetails>> {
        self.reap_expired();
        let ttl = req
            .ttl_seconds
            .unwrap_or(DEFAULT_LOCK_TTL_SECONDS)
            .clamp(MIN_LOCK_TTL_SECONDS, MAX_LOCK_TTL_SECONDS);
        let now = Utc::now();
        let expires_at = now + Duration::seconds(i64::from(ttl));

        let key = (vault_id.clone(), path.clone());
        let (outcome, action) = {
            let mut map = self.locks.write().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = map.get_mut(&key) {
                let is_owner_renewal = existing.owner_user_id == *user_id
                    && req
                        .lock_id
                        .as_deref()
                        .is_none_or(|lid| lid == existing.lock_id);
                if is_owner_renewal {
                    existing.expires_at = expires_at;
                    if req.reason.is_some() {
                        existing.reason.clone_from(&req.reason);
                    }
                    let renewed = existing.clone();
                    (
                        LockAcquireOutcome {
                            lock: renewed,
                            created: false,
                            forced_previous_owner: None,
                        },
                        LockChangeAction::Renewed,
                    )
                } else if req.force {
                    if !can_force {
                        return Err(Box::new(ProblemDetails::forbidden(
                            "Force-acquiring another user's lock requires vault admin privileges.",
                        )));
                    }
                    let prev_owner = existing.owner_user_id.clone();
                    let new_lock = AdvisoryLock {
                        lock_id: format!("lck_{}", Uuid::new_v4().simple()),
                        vault_id: vault_id.clone(),
                        path: path.clone(),
                        owner_user_id: user_id.clone(),
                        owner_display_name: display_name.to_owned(),
                        client_kind,
                        reason: req.reason.clone(),
                        acquired_at: now,
                        expires_at,
                    };
                    *existing = new_lock.clone();
                    (
                        LockAcquireOutcome {
                            lock: new_lock,
                            created: true,
                            forced_previous_owner: Some(prev_owner),
                        },
                        LockChangeAction::ForceReleased,
                    )
                } else {
                    return Err(Box::new(build_locked_problem(existing)));
                }
            } else {
                let new_lock = AdvisoryLock {
                    lock_id: format!("lck_{}", Uuid::new_v4().simple()),
                    vault_id: vault_id.clone(),
                    path: path.clone(),
                    owner_user_id: user_id.clone(),
                    owner_display_name: display_name.to_owned(),
                    client_kind,
                    reason: req.reason.clone(),
                    acquired_at: now,
                    expires_at,
                };
                map.insert(key, new_lock.clone());
                (
                    LockAcquireOutcome {
                        lock: new_lock,
                        created: true,
                        forced_previous_owner: None,
                    },
                    LockChangeAction::Acquired,
                )
            }
        };

        self.events.publish(
            vault_id,
            0,
            ServerEvent::LockChanged {
                path: path.clone(),
                action,
                lock: Some(outcome.lock.clone()),
            },
            None,
        );
        Ok(outcome)
    }

    /// Releases an advisory lock (either by owner or via `force=true` by vault/server admin).
    pub fn release(
        &self,
        vault_id: &VaultId,
        path: &VaultPath,
        lock_id: Option<&str>,
        user_id: &UserId,
        can_force: bool,
        force: bool,
    ) -> Result<LockReleaseOutcome, Box<ProblemDetails>> {
        self.reap_expired();
        let key = (vault_id.clone(), path.clone());
        let (outcome, action) = {
            let mut map = self.locks.write().unwrap_or_else(|e| e.into_inner());
            let Some(existing) = map.get(&key) else {
                return Ok(LockReleaseOutcome {
                    forced: false,
                    released_lock: None,
                });
            };
            let is_owner = existing.owner_user_id == *user_id;
            if is_owner {
                if let Some(lid) = lock_id
                    && lid != existing.lock_id
                    && !force
                {
                    return Err(Box::new(build_locked_problem(existing)));
                }
                let removed = map.remove(&key);
                (
                    LockReleaseOutcome {
                        forced: false,
                        released_lock: removed,
                    },
                    LockChangeAction::Released,
                )
            } else if force {
                if !can_force {
                    return Err(Box::new(ProblemDetails::forbidden(
                        "Force-releasing another user's lock requires vault admin privileges.",
                    )));
                }
                let removed = map.remove(&key);
                (
                    LockReleaseOutcome {
                        forced: true,
                        released_lock: removed,
                    },
                    LockChangeAction::ForceReleased,
                )
            } else {
                return Err(Box::new(build_locked_problem(existing)));
            }
        };

        self.events.publish(
            vault_id,
            0,
            ServerEvent::LockChanged {
                path: path.clone(),
                action,
                lock: outcome.released_lock.clone(),
            },
            None,
        );
        Ok(outcome)
    }

    /// Relocates any lock under `old_path` to `new_path` during rename/move.
    pub fn relocate(&self, vault_id: &VaultId, old_path: &VaultPath, new_path: &VaultPath) {
        let mut map = self.locks.write().unwrap_or_else(|e| e.into_inner());
        if let Some(mut lock) = map.remove(&(vault_id.clone(), old_path.clone())) {
            lock.path = new_path.clone();
            map.insert((vault_id.clone(), new_path.clone()), lock);
        }
    }
}

fn build_locked_problem(lock: &AdvisoryLock) -> ProblemDetails {
    let detail = format!(
        "{} is currently locked by {} until {}.",
        lock.path,
        lock.owner_display_name,
        lock.expires_at.to_rfc3339()
    );
    ProblemDetails::locked(
        detail,
        LockedResourceInfo {
            lock_id: lock.lock_id.clone(),
            path: Some(lock.path.clone()),
            owner_user_id: lock.owner_user_id.clone(),
            owner_display_name: lock.owner_display_name.clone(),
            expires_at: lock.expires_at,
            reason: lock.reason.clone(),
        },
    )
}
