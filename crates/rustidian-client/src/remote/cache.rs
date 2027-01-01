//! Bounded LRU read cache (default 256 MiB cap) for remote attachments and note bodies.

use rustidian_protocol::{Revision, VaultId, VaultPath};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, RwLock},
};

/// Default read cache capacity (256 MiB per `CLIENT_SERVER_ARCHITECTURE.md` §4.4).
pub const DEFAULT_CACHE_CAPACITY_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    vault_id: VaultId,
    path: VaultPath,
}

#[derive(Clone, Debug)]
pub struct CachedEntry {
    pub revision: Revision,
    pub mime: String,
    pub bytes: Arc<[u8]>,
}

struct Inner {
    max_bytes: usize,
    used_bytes: usize,
    entries: HashMap<CacheKey, CachedEntry>,
    order: VecDeque<CacheKey>,
}

/// Thread-safe bounded LRU byte cache keyed by `(VaultId, VaultPath)`.
pub struct BoundedReadCache {
    inner: RwLock<Inner>,
}

impl Default for BoundedReadCache {
    fn default() -> Self {
        Self::new(DEFAULT_CACHE_CAPACITY_BYTES)
    }
}

impl BoundedReadCache {
    #[must_use]
    pub fn new(max_bytes: usize) -> Self {
        Self {
            inner: RwLock::new(Inner {
                max_bytes,
                used_bytes: 0,
                entries: HashMap::new(),
                order: VecDeque::new(),
            }),
        }
    }

    #[must_use]
    pub fn used_bytes(&self) -> usize {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .used_bytes
    }

    #[must_use]
    pub fn get(&self, vault_id: &VaultId, path: &VaultPath) -> Option<CachedEntry> {
        let key = CacheKey {
            vault_id: vault_id.clone(),
            path: path.clone(),
        };
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let entry = inner.entries.get(&key)?.clone();
        // Promote key to MRU back of queue.
        if let Some(pos) = inner.order.iter().position(|k| k == &key) {
            inner.order.remove(pos);
        }
        inner.order.push_back(key);
        Some(entry)
    }

    pub fn insert(&self, vault_id: VaultId, path: VaultPath, entry: CachedEntry) {
        let size = entry.bytes.len();
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if size > inner.max_bytes {
            return;
        }
        let key = CacheKey { vault_id, path };
        if let Some(old) = inner.entries.remove(&key) {
            inner.used_bytes = inner.used_bytes.saturating_sub(old.bytes.len());
            if let Some(pos) = inner.order.iter().position(|k| k == &key) {
                inner.order.remove(pos);
            }
        }
        while inner.used_bytes + size > inner.max_bytes {
            let Some(evict_key) = inner.order.pop_front() else {
                break;
            };
            if let Some(evicted) = inner.entries.remove(&evict_key) {
                inner.used_bytes = inner.used_bytes.saturating_sub(evicted.bytes.len());
            }
        }
        inner.used_bytes += size;
        inner.entries.insert(key.clone(), entry);
        inner.order.push_back(key);
    }

    pub fn invalidate(&self, vault_id: &VaultId, path: &VaultPath) {
        let key = CacheKey {
            vault_id: vault_id.clone(),
            path: path.clone(),
        };
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if let Some(removed) = inner.entries.remove(&key) {
            inner.used_bytes = inner.used_bytes.saturating_sub(removed.bytes.len());
        }
        if let Some(pos) = inner.order.iter().position(|k| k == &key) {
            inner.order.remove(pos);
        }
    }

    pub fn clear_vault(&self, vault_id: &VaultId) {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let mut freed = 0usize;
        inner.entries.retain(|k, v| {
            if &k.vault_id == vault_id {
                freed = freed.saturating_add(v.bytes.len());
                false
            } else {
                true
            }
        });
        inner.used_bytes = inner.used_bytes.saturating_sub(freed);
        inner.order.retain(|k| &k.vault_id != vault_id);
    }
}
