//! Per-vault 24-event SSE broker with monotonic sequence IDs and `2,048`-event ring buffer
//! supporting `Last-Event-ID` replay and `vault.resync_required` eviction notifications.

use chrono::Utc;
use rustidian_protocol::{EventEnvelope, MutationId, ServerEvent, VaultId};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::broadcast;

/// Default bounded replay ring buffer size per vault (`limits.sse_replay_buffer`).
pub const DEFAULT_SSE_REPLAY_BUFFER: usize = 2_048;

struct VaultEventChannel {
    seq: AtomicU64,
    buffer: Mutex<VecDeque<(u64, EventEnvelope)>>,
    tx: broadcast::Sender<EventEnvelope>,
}

impl VaultEventChannel {
    fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(256));
        Self {
            seq: AtomicU64::new(0),
            buffer: Mutex::new(VecDeque::with_capacity(capacity.min(4096))),
            tx,
        }
    }
}

/// Subscription handle returned by [`EventBroker::subscribe`].
pub struct VaultEventSubscription {
    /// Buffered events replayed in order (or a single `vault.resync_required` envelope).
    pub replay: Vec<EventEnvelope>,
    /// Live broadcast receiver for subsequent events.
    pub rx: broadcast::Receiver<EventEnvelope>,
}

/// Multi-vault SSE event broker.
pub struct EventBroker {
    replay_capacity: usize,
    channels: RwLock<HashMap<VaultId, std::sync::Arc<VaultEventChannel>>>,
    all_tx: broadcast::Sender<EventEnvelope>,
}

impl EventBroker {
    #[must_use]
    pub fn new(replay_capacity: usize) -> Self {
        let cap = replay_capacity.max(64);
        let (all_tx, _) = broadcast::channel(cap.max(1024));
        Self {
            replay_capacity: cap,
            channels: RwLock::new(HashMap::new()),
            all_tx,
        }
    }

    /// Subscribes to all published events across every vault (used by MCP notification fan-out).
    #[must_use]
    pub fn subscribe_all(&self) -> broadcast::Receiver<EventEnvelope> {
        self.all_tx.subscribe()
    }

    fn channel_for(&self, vault_id: &VaultId) -> std::sync::Arc<VaultEventChannel> {
        if let Some(ch) = self
            .channels
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(vault_id)
            .cloned()
        {
            return ch;
        }
        let mut map = self.channels.write().unwrap_or_else(|e| e.into_inner());
        std::sync::Arc::clone(
            map.entry(vault_id.clone()).or_insert_with(|| {
                std::sync::Arc::new(VaultEventChannel::new(self.replay_capacity))
            }),
        )
    }

    /// Publishes an event for `vault_id`, assigns the next monotonic sequence ID,
    /// stores it in the bounded replay ring buffer, and broadcasts to live listeners.
    pub fn publish(
        &self,
        vault_id: &VaultId,
        vault_revision: u64,
        event: ServerEvent,
        mutation_id: Option<MutationId>,
    ) -> EventEnvelope {
        let ch = self.channel_for(vault_id);
        let id_num = ch.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let envelope = EventEnvelope {
            id: id_num.to_string(),
            event,
            vault_id: vault_id.clone(),
            vault_revision,
            timestamp: Utc::now(),
            mutation_id,
        };
        {
            let mut buf = ch.buffer.lock().unwrap_or_else(|e| e.into_inner());
            if buf.len() >= self.replay_capacity {
                buf.pop_front();
            }
            buf.push_back((id_num, envelope.clone()));
        }
        let _ = ch.tx.send(envelope.clone());
        let _ = self.all_tx.send(envelope.clone());
        envelope
    }

    /// Subscribes to `vault_id`, optionally replaying all events strictly after `last_event_id`.
    ///
    /// If `last_event_id` is invalid or has been evicted from the ring buffer, emits a
    /// synthetic `vault.resync_required` event at the front of `replay`.
    #[must_use]
    pub fn subscribe(
        &self,
        vault_id: &VaultId,
        last_event_id: Option<&str>,
    ) -> VaultEventSubscription {
        let ch = self.channel_for(vault_id);
        let rx = ch.tx.subscribe();
        let mut replay = Vec::new();

        if let Some(raw_id) = last_event_id.filter(|s| !s.trim().is_empty()) {
            let current_seq = ch.seq.load(Ordering::SeqCst);
            let buf = ch.buffer.lock().unwrap_or_else(|e| e.into_inner());
            match raw_id.trim().parse::<u64>() {
                Ok(parsed) => {
                    let oldest_id = buf.front().map(|(id, _)| *id);
                    if parsed > current_seq {
                        replay.push(EventEnvelope {
                            id: current_seq.to_string(),
                            event: ServerEvent::VaultResyncRequired {
                                reason: format!(
                                    "Last-Event-ID {parsed} is ahead of server sequence {current_seq}"
                                ),
                            },
                            vault_id: vault_id.clone(),
                            vault_revision: 0,
                            timestamp: Utc::now(),
                            mutation_id: None,
                        });
                    } else if parsed < current_seq
                        && oldest_id.is_some_and(|oldest| parsed + 1 < oldest)
                    {
                        replay.push(EventEnvelope {
                            id: current_seq.to_string(),
                            event: ServerEvent::VaultResyncRequired {
                                reason: format!(
                                    "Last-Event-ID {parsed} was evicted from the SSE replay buffer"
                                ),
                            },
                            vault_id: vault_id.clone(),
                            vault_revision: 0,
                            timestamp: Utc::now(),
                            mutation_id: None,
                        });
                    } else {
                        for (id, env) in buf.iter() {
                            if *id > parsed {
                                replay.push(env.clone());
                            }
                        }
                    }
                }
                Err(_) => {
                    replay.push(EventEnvelope {
                        id: current_seq.to_string(),
                        event: ServerEvent::VaultResyncRequired {
                            reason: format!("Invalid Last-Event-ID '{raw_id}'"),
                        },
                        vault_id: vault_id.clone(),
                        vault_revision: 0,
                        timestamp: Utc::now(),
                        mutation_id: None,
                    });
                }
            }
        }

        VaultEventSubscription { replay, rx }
    }

    /// Removes the event channel for a deleted vault.
    pub fn remove_vault(&self, vault_id: &VaultId) {
        self.channels
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(vault_id);
    }
}
