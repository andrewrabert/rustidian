//! Deterministic, non-interleaving Fugue UTF-8 sequence CRDT (`TextCrdt`).
//!
//! Each inserted Unicode scalar run carries a globally unique `(actor_id, clock)` ID,
//! `origin_left`, `origin_right`, and Fugue tree attachment `(parent, side)`. Concurrent
//! insertions at the same attachment point break ties strictly by `(actor_id, clock)`
//! ascending, guaranteeing Strong Eventual Consistency (SEC) and zero character
//! interleaving regardless of network delivery order.

use super::{
    ApplyResult, CrdtError, EXTERNAL_ACTOR_ID, FRAME_KIND_TEXT_SV, FRAME_KIND_TEXT_UPDATE, ItemId,
    MAX_OPS_PER_UPDATE, MAX_UPDATE_BYTES, StateVector, unwrap_frame, validate_no_nul, wrap_frame,
};
use rustidian_protocol::{AnchorAssoc, RelativeAnchor};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Attachment side in the Fugue sequence tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Side {
    Left,
    Right,
}

/// Atomic run insertion operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InsertOp {
    /// Starting `(actor_id, clock)` for the first Unicode scalar in `text`.
    pub id: ItemId,
    pub origin_left: Option<ItemId>,
    pub origin_right: Option<ItemId>,
    pub parent: Option<ItemId>,
    pub side: Side,
    pub text: String,
}

/// Contiguous tombstone deletion range for a single actor's clocks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteOp {
    pub actor_id: u64,
    pub start_clock: u64,
    pub len: u64,
}

/// Compact, self-contained CRDT text delta or state snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextUpdate {
    pub compaction_epoch: u64,
    pub inserts: Vec<InsertOp>,
    pub deletes: Vec<DeleteOp>,
}

impl TextUpdate {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inserts.is_empty() && self.deletes.is_empty()
    }
}

#[derive(Clone, Debug)]
struct Block {
    actor_id: u64,
    clock: u64,
    origin_left: Option<ItemId>,
    origin_right: Option<ItemId>,
    parent: Option<ItemId>,
    side: Side,
    text: String,
    char_len: usize,
    deleted: bool,
    left_children: Vec<usize>,
    right_children: Vec<usize>,
}

impl Block {
    fn id(&self) -> ItemId {
        (self.actor_id, self.clock)
    }

    fn end_clock(&self) -> u64 {
        self.clock.saturating_add(self.char_len as u64)
    }

    fn live_bytes(&self) -> usize {
        if self.deleted { 0 } else { self.text.len() }
    }

    fn live_chars(&self) -> usize {
        if self.deleted { 0 } else { self.char_len }
    }
}

/// Deterministic, panic-safe Fugue UTF-8 sequence CRDT.
#[derive(Clone, Debug)]
pub struct TextCrdt {
    compaction_epoch: u64,
    blocks: Vec<Block>,
    root_children: Vec<usize>,
    /// `actor_id -> (start_clock -> block_idx)` for O(log N) item lookup.
    actor_blocks: BTreeMap<u64, BTreeMap<u64, usize>>,
    /// Highest allocated clock (exclusive) seen per actor across integrated + pending ops.
    max_clocks: BTreeMap<u64, u64>,
    /// Out-of-order insertions waiting for their causal `parent` item to arrive.
    pending_inserts: Vec<InsertOp>,
    /// Out-of-order deletions targeting clocks whose insertions have not arrived yet.
    pending_deletes: BTreeMap<u64, Vec<(u64, u64)>>,
    /// Cached in-order traversal of all blocks (including tombstones).
    order: Vec<usize>,
    /// Reverse lookup `block_idx -> position in order`.
    block_order_pos: Vec<usize>,
    /// Prefix sums of live UTF-8 byte lengths (`len == order.len() + 1`).
    byte_prefix: Vec<usize>,
    /// Prefix sums of live Unicode scalar counts (`len == order.len() + 1`).
    char_prefix: Vec<usize>,
    /// Total live UTF-8 bytes.
    total_live_bytes: usize,
    /// Total deleted (tombstone) UTF-8 bytes.
    total_deleted_bytes: usize,
    /// Total live Unicode scalar count.
    total_live_chars: usize,
}

impl Default for TextCrdt {
    fn default() -> Self {
        Self::new(1)
    }
}

impl TextCrdt {
    /// Creates an empty text CRDT at the given compaction epoch.
    #[must_use]
    pub fn new(compaction_epoch: u64) -> Self {
        Self {
            compaction_epoch,
            blocks: Vec::new(),
            root_children: Vec::new(),
            actor_blocks: BTreeMap::new(),
            max_clocks: BTreeMap::new(),
            pending_inserts: Vec::new(),
            pending_deletes: BTreeMap::new(),
            order: Vec::new(),
            block_order_pos: Vec::new(),
            byte_prefix: vec![0],
            char_prefix: vec![0],
            total_live_bytes: 0,
            total_deleted_bytes: 0,
            total_live_chars: 0,
        }
    }

    /// Cold-seeds a fresh CRDT from exact UTF-8 Markdown text under reserved `actor_id = 0`.
    pub fn seed_from_text(text: &str, compaction_epoch: u64) -> Result<Self, CrdtError> {
        validate_no_nul(text)?;
        let mut doc = Self::new(compaction_epoch);
        if !text.is_empty() {
            let op = InsertOp {
                id: (EXTERNAL_ACTOR_ID, 0),
                origin_left: None,
                origin_right: None,
                parent: None,
                side: Side::Right,
                text: text.to_owned(),
            };
            doc.integrate_insert(op)?;
            doc.rebuild_index();
        }
        Ok(doc)
    }

    #[must_use]
    pub fn compaction_epoch(&self) -> u64 {
        self.compaction_epoch
    }

    #[must_use]
    pub fn len_bytes(&self) -> usize {
        self.total_live_bytes
    }

    #[must_use]
    pub fn len_chars(&self) -> usize {
        self.total_live_chars
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.total_live_bytes == 0
    }

    /// Materializes the exact live UTF-8 document bytes.
    #[must_use]
    pub fn text(&self) -> String {
        let mut out = String::with_capacity(self.total_live_bytes);
        for &idx in &self.order {
            let b = &self.blocks[idx];
            if !b.deleted {
                out.push_str(&b.text);
            }
        }
        out
    }

    /// Fraction of document bytes currently occupied by tombstones (`0.0..=1.0`).
    #[must_use]
    pub fn tombstone_ratio(&self) -> f32 {
        let total = self.total_live_bytes + self.total_deleted_bytes;
        if total == 0 {
            0.0
        } else {
            self.total_deleted_bytes as f32 / total as f32
        }
    }

    /// Returns the contiguous integrated causal frontier per actor.
    #[must_use]
    pub fn state_vector(&self) -> StateVector {
        let mut sv = StateVector::new();
        for (&actor_id, map) in &self.actor_blocks {
            let mut next = 0u64;
            for (&start, &idx) in map {
                if start == next {
                    next = self.blocks[idx].end_clock();
                } else if start > next {
                    break;
                }
            }
            if next > 0 {
                sv.insert(actor_id, next);
            }
        }
        sv
    }

    /// Encodes the current state vector with the versioned `rustidian.collab.v1` header.
    #[must_use]
    pub fn encode_state_vector(&self) -> Vec<u8> {
        let sv = self.state_vector();
        let mut payload = Vec::with_capacity(4 + sv.len() * 16);
        let count = u32::try_from(sv.len()).unwrap_or(u32::MAX);
        payload.extend_from_slice(&count.to_le_bytes());
        for (actor, clock) in sv {
            payload.extend_from_slice(&actor.to_le_bytes());
            payload.extend_from_slice(&clock.to_le_bytes());
        }
        wrap_frame(FRAME_KIND_TEXT_SV, &payload)
    }

    /// Decodes a state vector frame with strict bounds and checksum verification.
    pub fn decode_state_vector(bytes: &[u8]) -> Result<StateVector, CrdtError> {
        let payload = unwrap_frame(bytes, FRAME_KIND_TEXT_SV, MAX_UPDATE_BYTES)?;
        if payload.len() < 4 {
            return Err(CrdtError::MalformedFrame("truncated state vector".into()));
        }
        let count = u32::from_le_bytes(
            payload[0..4]
                .try_into()
                .map_err(|_| CrdtError::MalformedFrame("missing sv count".into()))?,
        ) as usize;
        if count > MAX_OPS_PER_UPDATE {
            return Err(CrdtError::TooManyOps {
                count,
                max_ops: MAX_OPS_PER_UPDATE,
            });
        }
        let expected_len = 4usize
            .checked_add(
                count
                    .checked_mul(16)
                    .ok_or_else(|| CrdtError::MalformedFrame("sv count overflow".into()))?,
            )
            .ok_or_else(|| CrdtError::MalformedFrame("sv length overflow".into()))?;
        if payload.len() != expected_len {
            return Err(CrdtError::MalformedFrame(
                "state vector byte length mismatch".into(),
            ));
        }
        let mut sv = StateVector::new();
        let mut pos = 4;
        for _ in 0..count {
            let actor = u64::from_le_bytes(
                payload[pos..pos + 8]
                    .try_into()
                    .map_err(|_| CrdtError::MalformedFrame("bad sv actor".into()))?,
            );
            let clock = u64::from_le_bytes(
                payload[pos + 8..pos + 16]
                    .try_into()
                    .map_err(|_| CrdtError::MalformedFrame("bad sv clock".into()))?,
            );
            sv.insert(actor, clock);
            pos += 16;
        }
        Ok(sv)
    }

    /// Computes a minimal delta containing all insertions unseen by `remote_sv`
    /// plus the coalesced tombstone DeleteSet so both inserts and deletes converge.
    #[must_use]
    pub fn encode_diff_since(&self, remote_sv: &StateVector) -> TextUpdate {
        let mut inserts: Vec<InsertOp> = Vec::new();
        // Emit blocks in topological parent-before-child order via pre-order traversal,
        // coalescing contiguous same-actor right-chained runs for compact wire frames.
        let mut push_insert = |op: InsertOp| {
            if let Some(prev) = inserts.last_mut() {
                let prev_end = prev.id.1 + prev.text.chars().count() as u64;
                if prev.id.0 == op.id.0
                    && op.id.1 == prev_end
                    && op.side == Side::Right
                    && op.parent == Some((prev.id.0, prev_end - 1))
                    && op.origin_left == Some((prev.id.0, prev_end - 1))
                    && op.origin_right == prev.origin_right
                {
                    prev.text.push_str(&op.text);
                    return;
                }
            }
            inserts.push(op);
        };
        let mut stack: Vec<usize> = self.root_children.iter().rev().copied().collect();
        while let Some(idx) = stack.pop() {
            let b = &self.blocks[idx];
            let remote_clock = remote_sv.get(&b.actor_id).copied().unwrap_or(0);
            if b.end_clock() > remote_clock {
                if b.clock >= remote_clock {
                    push_insert(InsertOp {
                        id: b.id(),
                        origin_left: b.origin_left,
                        origin_right: b.origin_right,
                        parent: b.parent,
                        side: b.side,
                        text: b.text.clone(),
                    });
                } else {
                    let skip_chars = (remote_clock - b.clock) as usize;
                    let byte_off = nth_char_byte_offset(&b.text, skip_chars);
                    let suffix = b.text[byte_off..].to_owned();
                    if !suffix.is_empty() {
                        let prev = Some((b.actor_id, remote_clock - 1));
                        push_insert(InsertOp {
                            id: (b.actor_id, remote_clock),
                            origin_left: prev,
                            origin_right: b.origin_right,
                            parent: prev,
                            side: Side::Right,
                            text: suffix,
                        });
                    }
                }
            }
            for &child in b.right_children.iter().rev() {
                stack.push(child);
            }
            for &child in b.left_children.iter().rev() {
                stack.push(child);
            }
        }
        // Include any still-buffered inserts not yet seen by remote.
        for op in &self.pending_inserts {
            let remote_clock = remote_sv.get(&op.id.0).copied().unwrap_or(0);
            let op_end = op.id.1.saturating_add(op.text.chars().count() as u64);
            if op_end > remote_clock {
                push_insert(op.clone());
            }
        }

        // Coalesce all deleted clock ranges across integrated blocks and pending deletes.
        let mut raw_deletes: BTreeMap<u64, Vec<(u64, u64)>> = BTreeMap::new();
        for b in &self.blocks {
            if b.deleted && b.char_len > 0 {
                raw_deletes
                    .entry(b.actor_id)
                    .or_default()
                    .push((b.clock, b.end_clock()));
            }
        }
        for (&actor_id, ranges) in &self.pending_deletes {
            let entry = raw_deletes.entry(actor_id).or_default();
            for &(s, e) in ranges {
                if e > s {
                    entry.push((s, e));
                }
            }
        }
        let mut deletes = Vec::new();
        for (actor_id, mut ranges) in raw_deletes {
            coalesce_intervals(&mut ranges);
            for (s, e) in ranges {
                deletes.push(DeleteOp {
                    actor_id,
                    start_clock: s,
                    len: e - s,
                });
            }
        }

        TextUpdate {
            compaction_epoch: self.compaction_epoch,
            inserts,
            deletes,
        }
    }

    /// Encodes a [`TextUpdate`] into versioned `rustidian.collab.v1` binary bytes.
    #[must_use]
    pub fn encode_update_bytes(update: &TextUpdate) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&update.compaction_epoch.to_le_bytes());
        let ins_count = u32::try_from(update.inserts.len()).unwrap_or(u32::MAX);
        payload.extend_from_slice(&ins_count.to_le_bytes());
        for op in &update.inserts {
            payload.extend_from_slice(&op.id.0.to_le_bytes());
            payload.extend_from_slice(&op.id.1.to_le_bytes());
            let mut flags = 0u8;
            if op.origin_left.is_some() {
                flags |= 1 << 0;
            }
            if op.origin_right.is_some() {
                flags |= 1 << 1;
            }
            if op.parent.is_some() {
                flags |= 1 << 2;
            }
            if op.side == Side::Right {
                flags |= 1 << 3;
            }
            payload.push(flags);
            if let Some((a, c)) = op.origin_left {
                payload.extend_from_slice(&a.to_le_bytes());
                payload.extend_from_slice(&c.to_le_bytes());
            }
            if let Some((a, c)) = op.origin_right {
                payload.extend_from_slice(&a.to_le_bytes());
                payload.extend_from_slice(&c.to_le_bytes());
            }
            if let Some((a, c)) = op.parent {
                payload.extend_from_slice(&a.to_le_bytes());
                payload.extend_from_slice(&c.to_le_bytes());
            }
            let text_len = u32::try_from(op.text.len()).unwrap_or(u32::MAX);
            payload.extend_from_slice(&text_len.to_le_bytes());
            payload.extend_from_slice(op.text.as_bytes());
        }
        let del_count = u32::try_from(update.deletes.len()).unwrap_or(u32::MAX);
        payload.extend_from_slice(&del_count.to_le_bytes());
        for del in &update.deletes {
            payload.extend_from_slice(&del.actor_id.to_le_bytes());
            payload.extend_from_slice(&del.start_clock.to_le_bytes());
            payload.extend_from_slice(&del.len.to_le_bytes());
        }
        wrap_frame(FRAME_KIND_TEXT_UPDATE, &payload)
    }

    /// Panic-safe, bounded decoder for `rustidian.collab.v1` text update frames.
    pub fn decode_update_bytes(bytes: &[u8], max_bytes: usize) -> Result<TextUpdate, CrdtError> {
        let effective_max = max_bytes.min(MAX_UPDATE_BYTES);
        let payload = unwrap_frame(bytes, FRAME_KIND_TEXT_UPDATE, effective_max)?;
        let mut cur = ByteCursor::new(payload);
        let compaction_epoch = cur.read_u64()?;
        let ins_count = cur.read_u32()? as usize;
        if ins_count > MAX_OPS_PER_UPDATE {
            return Err(CrdtError::TooManyOps {
                count: ins_count,
                max_ops: MAX_OPS_PER_UPDATE,
            });
        }
        let mut inserts = Vec::with_capacity(ins_count.min(4096));
        let mut total_text_bytes = 0usize;
        for _ in 0..ins_count {
            let actor = cur.read_u64()?;
            let clock = cur.read_u64()?;
            let flags = cur.read_u8()?;
            if flags & !0x0F != 0 {
                return Err(CrdtError::MalformedFrame(
                    "reserved insert flag bits set".into(),
                ));
            }
            let origin_left = if flags & (1 << 0) != 0 {
                Some((cur.read_u64()?, cur.read_u64()?))
            } else {
                None
            };
            let origin_right = if flags & (1 << 1) != 0 {
                Some((cur.read_u64()?, cur.read_u64()?))
            } else {
                None
            };
            let parent = if flags & (1 << 2) != 0 {
                Some((cur.read_u64()?, cur.read_u64()?))
            } else {
                None
            };
            let side = if flags & (1 << 3) != 0 {
                Side::Right
            } else {
                Side::Left
            };
            let text_len = cur.read_u32()? as usize;
            total_text_bytes = total_text_bytes.saturating_add(text_len);
            if total_text_bytes > effective_max {
                return Err(CrdtError::UpdateTooLarge {
                    bytes: total_text_bytes,
                    max_bytes: effective_max,
                });
            }
            let slice = cur.read_slice(text_len)?;
            let text_str = std::str::from_utf8(slice).map_err(|_| CrdtError::InvalidUtf8)?;
            validate_no_nul(text_str)?;
            if text_str.is_empty() {
                return Err(CrdtError::MalformedFrame("empty insert op text".into()));
            }
            let char_len = text_str.chars().count() as u64;
            if clock.checked_add(char_len).is_none() {
                return Err(CrdtError::MalformedFrame("insert clock overflow".into()));
            }
            inserts.push(InsertOp {
                id: (actor, clock),
                origin_left,
                origin_right,
                parent,
                side,
                text: text_str.to_owned(),
            });
        }

        let del_count = cur.read_u32()? as usize;
        let total_ops = ins_count.saturating_add(del_count);
        if total_ops > MAX_OPS_PER_UPDATE {
            return Err(CrdtError::TooManyOps {
                count: total_ops,
                max_ops: MAX_OPS_PER_UPDATE,
            });
        }
        let mut deletes = Vec::with_capacity(del_count.min(4096));
        for _ in 0..del_count {
            let actor_id = cur.read_u64()?;
            let start_clock = cur.read_u64()?;
            let len = cur.read_u64()?;
            if len == 0 || start_clock.checked_add(len).is_none() {
                return Err(CrdtError::MalformedFrame("invalid delete range".into()));
            }
            deletes.push(DeleteOp {
                actor_id,
                start_clock,
                len,
            });
        }
        if cur.remaining() != 0 {
            return Err(CrdtError::MalformedFrame(
                "trailing unparsed bytes in update frame".into(),
            ));
        }

        Ok(TextUpdate {
            compaction_epoch,
            inserts,
            deletes,
        })
    }

    /// Applies a local UTF-8 byte-range replacement, returning the compact CRDT delta.
    pub fn apply_local_replace(
        &mut self,
        actor_id: u64,
        start_byte: usize,
        end_byte: usize,
        replacement: &str,
    ) -> Result<TextUpdate, CrdtError> {
        validate_no_nul(replacement)?;
        if start_byte > end_byte || end_byte > self.total_live_bytes {
            return Err(CrdtError::OutOfBounds {
                start: start_byte,
                end: end_byte,
                len: self.total_live_bytes,
            });
        }
        self.validate_live_char_boundary(start_byte)?;
        self.validate_live_char_boundary(end_byte)?;

        let mut deletes = Vec::new();
        let mut inserts = Vec::new();

        if start_byte < end_byte {
            deletes = self.delete_live_byte_range(start_byte, end_byte);
        }

        if !replacement.is_empty() {
            let op = self.insert_at_live_byte(actor_id, start_byte, replacement)?;
            inserts.push(op);
        }

        if !deletes.is_empty() || !inserts.is_empty() {
            self.rebuild_index();
        }

        Ok(TextUpdate {
            compaction_epoch: self.compaction_epoch,
            inserts,
            deletes,
        })
    }

    /// Applies a remote or replayed [`TextUpdate`] idempotently, commutatively, and
    /// safely even under out-of-order delivery.
    pub fn apply_update(&mut self, update: &TextUpdate) -> Result<ApplyResult, CrdtError> {
        let total_ops = update.inserts.len().saturating_add(update.deletes.len());
        if total_ops > MAX_OPS_PER_UPDATE {
            return Err(CrdtError::TooManyOps {
                count: total_ops,
                max_ops: MAX_OPS_PER_UPDATE,
            });
        }
        let mut total_bytes = 0usize;
        for op in &update.inserts {
            validate_no_nul(&op.text)?;
            if op.text.is_empty() {
                return Err(CrdtError::MalformedFrame("empty insert op text".into()));
            }
            total_bytes = total_bytes.saturating_add(op.text.len());
            if total_bytes > MAX_UPDATE_BYTES {
                return Err(CrdtError::UpdateTooLarge {
                    bytes: total_bytes,
                    max_bytes: MAX_UPDATE_BYTES,
                });
            }
            let char_len = op.text.chars().count() as u64;
            if op.id.1.checked_add(char_len).is_none() {
                return Err(CrdtError::MalformedFrame("insert clock overflow".into()));
            }
        }
        for del in &update.deletes {
            if del.len == 0 || del.start_clock.checked_add(del.len).is_none() {
                return Err(CrdtError::MalformedFrame("invalid delete op".into()));
            }
        }

        let mut changed = false;
        let mut applied_ops = 0usize;

        for op in &update.inserts {
            let char_len = op.text.chars().count() as u64;
            let op_end = op.id.1 + char_len;
            let entry = self.max_clocks.entry(op.id.0).or_insert(0);
            if op_end > *entry {
                *entry = op_end;
            }
            if self.is_fully_integrated(op.id.0, op.id.1, op_end) {
                continue;
            }
            if self.can_integrate_insert(op) {
                if self.integrate_insert(op.clone())? {
                    changed = true;
                    applied_ops += 1;
                }
            } else {
                if self.pending_inserts.len() >= MAX_OPS_PER_UPDATE {
                    return Err(CrdtError::BufferLimitExceeded {
                        count: self.pending_inserts.len() + 1,
                        max_ops: MAX_OPS_PER_UPDATE,
                    });
                }
                if !self.pending_inserts.iter().any(|p| p.id == op.id) {
                    self.pending_inserts.push(op.clone());
                }
            }
        }

        // Drain any buffered out-of-order inserts whose causal parents are now present.
        loop {
            let mut progressed = false;
            let mut remaining = Vec::with_capacity(self.pending_inserts.len());
            let pending = std::mem::take(&mut self.pending_inserts);
            for op in pending {
                let op_end = op.id.1 + op.text.chars().count() as u64;
                if self.is_fully_integrated(op.id.0, op.id.1, op_end) {
                    continue;
                }
                if self.can_integrate_insert(&op) {
                    if self.integrate_insert(op)? {
                        changed = true;
                        applied_ops += 1;
                    }
                    progressed = true;
                } else {
                    remaining.push(op);
                }
            }
            self.pending_inserts = remaining;
            if !progressed {
                break;
            }
        }

        for del in &update.deletes {
            if self.apply_delete_op(del) {
                changed = true;
                applied_ops += 1;
            }
        }

        if changed {
            self.rebuild_index();
        }

        Ok(ApplyResult {
            changed,
            applied_ops,
            buffered_ops: self.pending_inserts.len(),
        })
    }

    /// Converts a live UTF-8 byte offset into its Unicode scalar (`char`) index.
    #[must_use]
    pub fn byte_to_char(&self, byte_offset: usize) -> usize {
        let clamped = byte_offset.min(self.total_live_bytes);
        if clamped == 0 {
            return 0;
        }
        if clamped == self.total_live_bytes {
            return self.total_live_chars;
        }
        let pos = self.find_live_order_pos_for_byte(clamped);
        let b = &self.blocks[self.order[pos]];
        let offset_in_block = clamped - self.byte_prefix[pos];
        let mut chars_in_block = 0usize;
        for (idx, _) in b.text.char_indices() {
            if idx >= offset_in_block {
                break;
            }
            chars_in_block += 1;
        }
        self.char_prefix[pos] + chars_in_block
    }

    /// Converts a live Unicode scalar (`char`) index into its UTF-8 byte offset.
    #[must_use]
    pub fn char_to_byte(&self, char_index: usize) -> usize {
        let clamped = char_index.min(self.total_live_chars);
        if clamped == 0 {
            return 0;
        }
        if clamped == self.total_live_chars {
            return self.total_live_bytes;
        }
        let pos = self.find_live_order_pos_for_char(clamped);
        let b = &self.blocks[self.order[pos]];
        let offset_chars = clamped - self.char_prefix[pos];
        self.byte_prefix[pos] + nth_char_byte_offset(&b.text, offset_chars)
    }

    /// Creates a CRDT-stable [`RelativeAnchor`] from a live UTF-8 byte offset.
    #[must_use]
    pub fn anchor_from_byte(&self, byte_offset: usize, assoc: AnchorAssoc) -> RelativeAnchor {
        let clamped = byte_offset.min(self.total_live_bytes);
        if self.total_live_bytes == 0 {
            return RelativeAnchor {
                item_id: None,
                assoc,
            };
        }
        match assoc {
            AnchorAssoc::After => {
                if clamped == 0 {
                    RelativeAnchor {
                        item_id: None,
                        assoc: AnchorAssoc::After,
                    }
                } else {
                    // Anchor immediately after the character preceding `clamped`.
                    let prev_char_idx = self.byte_to_char(clamped) - 1;
                    let id = self.live_item_id_at_char(prev_char_idx);
                    RelativeAnchor {
                        item_id: id,
                        assoc: AnchorAssoc::After,
                    }
                }
            }
            AnchorAssoc::Before => {
                if clamped < self.total_live_bytes {
                    let char_idx = self.byte_to_char(clamped);
                    let id = self.live_item_id_at_char(char_idx);
                    RelativeAnchor {
                        item_id: id,
                        assoc: AnchorAssoc::Before,
                    }
                } else {
                    let last_id = self.live_item_id_at_char(self.total_live_chars - 1);
                    RelativeAnchor {
                        item_id: last_id,
                        assoc: AnchorAssoc::After,
                    }
                }
            }
        }
    }

    /// Creates a CRDT-stable [`RelativeAnchor`] from a live Unicode scalar (`char`) index.
    #[must_use]
    pub fn anchor_from_char(&self, char_index: usize, assoc: AnchorAssoc) -> RelativeAnchor {
        let byte = self.char_to_byte(char_index);
        self.anchor_from_byte(byte, assoc)
    }

    /// Resolves a [`RelativeAnchor`] to its current live UTF-8 byte offset.
    #[must_use]
    pub fn resolve_anchor_to_byte(&self, anchor: &RelativeAnchor) -> usize {
        let Some((actor, clock)) = anchor.item_id else {
            return 0;
        };
        let Some((block_idx, offset_chars)) = self.find_item_block(actor, clock) else {
            return 0;
        };
        let order_pos = self.block_order_pos[block_idx];
        let b = &self.blocks[block_idx];
        let base = self.byte_prefix[order_pos];
        if b.deleted {
            return base;
        }
        match anchor.assoc {
            AnchorAssoc::Before => base + nth_char_byte_offset(&b.text, offset_chars),
            AnchorAssoc::After => base + nth_char_byte_offset(&b.text, offset_chars + 1),
        }
    }

    /// Resolves a [`RelativeAnchor`] to its current live Unicode scalar (`char`) index.
    #[must_use]
    pub fn resolve_anchor_to_char(&self, anchor: &RelativeAnchor) -> usize {
        let Some((actor, clock)) = anchor.item_id else {
            return 0;
        };
        let Some((block_idx, offset_chars)) = self.find_item_block(actor, clock) else {
            return 0;
        };
        let order_pos = self.block_order_pos[block_idx];
        let b = &self.blocks[block_idx];
        let base = self.char_prefix[order_pos];
        if b.deleted {
            return base;
        }
        match anchor.assoc {
            AnchorAssoc::Before => base + offset_chars,
            AnchorAssoc::After => base + offset_chars + 1,
        }
    }

    /// Ingests an out-of-band external filesystem edit (`last_materialized -> new_disk_text`)
    /// under `actor_id = 0` (`origin = ExternalFs`) while preserving concurrent in-memory edits.
    pub fn ingest_external_text(
        &mut self,
        last_materialized: &str,
        new_disk_text: &str,
    ) -> Result<Option<TextUpdate>, CrdtError> {
        validate_no_nul(new_disk_text)?;
        if last_materialized == new_disk_text {
            return Ok(None);
        }
        let edits = diff_to_byte_edits(last_materialized, new_disk_text);
        if edits.is_empty() {
            return Ok(None);
        }
        let update = self.apply_patch_at_base(last_materialized, &edits, EXTERNAL_ACTOR_ID)?;
        if update.is_empty() {
            Ok(None)
        } else {
            Ok(Some(update))
        }
    }

    /// Translates byte-range edits relative to `base_text` onto the current live CRDT
    /// state (via `imara-diff` alignment) and applies them in one atomic CRDT transaction.
    pub fn apply_patch_at_base(
        &mut self,
        base_text: &str,
        edits: &[(usize, usize, String)],
        actor_id: u64,
    ) -> Result<TextUpdate, CrdtError> {
        let mut sorted: Vec<(usize, usize, &str)> = Vec::with_capacity(edits.len());
        for (start, end, rep) in edits {
            validate_no_nul(rep)?;
            if *start > *end || *end > base_text.len() {
                return Err(CrdtError::OutOfBounds {
                    start: *start,
                    end: *end,
                    len: base_text.len(),
                });
            }
            if !base_text.is_char_boundary(*start) {
                return Err(CrdtError::InvalidCharBoundary { offset: *start });
            }
            if !base_text.is_char_boundary(*end) {
                return Err(CrdtError::InvalidCharBoundary { offset: *end });
            }
            sorted.push((*start, *end, rep.as_str()));
        }
        sorted.sort_by_key(|&(s, e, _)| (s, e));
        for pair in sorted.windows(2) {
            if pair[0].1 > pair[1].0 {
                return Err(CrdtError::OverlappingEdits);
            }
        }

        let live_text = self.text();
        let hunks = if live_text == base_text {
            Vec::new()
        } else {
            diff_to_byte_edits(base_text, &live_text)
        };

        // Translate every edit from base_text coordinates to live_text coordinates.
        let mut live_edits: Vec<(usize, usize, &str)> = Vec::with_capacity(sorted.len());
        for (b_start, b_end, rep) in sorted {
            let l_start = map_base_to_live(b_start, false, &hunks, live_text.len());
            let l_end = if b_start == b_end {
                l_start
            } else {
                map_base_to_live(b_end, true, &hunks, live_text.len()).max(l_start)
            };
            live_edits.push((l_start, l_end, rep));
        }

        // Apply from highest byte offset downward so earlier byte offsets stay valid.
        let mut combined = TextUpdate {
            compaction_epoch: self.compaction_epoch,
            inserts: Vec::new(),
            deletes: Vec::new(),
        };
        let mut upper_bound = live_text.len();
        for (l_start, l_end, rep) in live_edits.into_iter().rev() {
            let clamped_end = l_end.min(upper_bound);
            let clamped_start = l_start.min(clamped_end);
            let step = self.apply_local_replace(actor_id, clamped_start, clamped_end, rep)?;
            combined.inserts.extend(step.inserts);
            combined.deletes.extend(step.deletes);
            upper_bound = clamped_start;
        }
        Ok(combined)
    }

    /// Compacts the document by dropping all tombstones, incrementing `compaction_epoch`,
    /// and preserving the exact live UTF-8 bytes.
    #[must_use]
    pub fn compact(&self) -> (TextCrdt, TextUpdate) {
        let next_epoch = self.compaction_epoch.saturating_add(1);
        let live = self.text();
        // Live text in a valid TextCrdt is guaranteed NUL-free.
        let compacted =
            Self::seed_from_text(&live, next_epoch).unwrap_or_else(|_| Self::new(next_epoch));
        let snapshot = compacted.encode_diff_since(&StateVector::default());
        (compacted, snapshot)
    }

    /// Internal helper used by [`super::undo::CollabUndoManager`] to inspect exact live
    /// `(ItemId, char_slice)` segments covered by a byte range before deletion.
    pub(crate) fn collect_live_segments_in_byte_range(
        &self,
        start_byte: usize,
        end_byte: usize,
    ) -> Vec<(ItemId, String)> {
        if start_byte >= end_byte || end_byte > self.total_live_bytes {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut pos = self.find_live_order_pos_for_byte(start_byte);
        while pos < self.order.len() && self.byte_prefix[pos] < end_byte {
            let b = &self.blocks[self.order[pos]];
            if !b.deleted {
                let b_start = self.byte_prefix[pos];
                let b_end = b_start + b.text.len();
                let slice_start = start_byte.saturating_sub(b_start);
                let slice_end = end_byte.min(b_end) - b_start;
                if slice_start < slice_end {
                    let prefix_chars = b.text[..slice_start].chars().count() as u64;
                    out.push((
                        (b.actor_id, b.clock + prefix_chars),
                        b.text[slice_start..slice_end].to_owned(),
                    ));
                }
            }
            pos += 1;
        }
        out
    }

    /// Internal helper returning a deterministic document-order sort key `(order_pos, offset)`
    /// for a [`RelativeAnchor`], stable even when the anchored item is tombstoned.
    pub(crate) fn anchor_tree_order_key(&self, anchor: &RelativeAnchor) -> (usize, usize) {
        let Some((actor, clock)) = anchor.item_id else {
            return (0, 0);
        };
        let Some((block_idx, offset_chars)) = self.find_item_block(actor, clock) else {
            return (0, 0);
        };
        (self.block_order_pos[block_idx] + 1, offset_chars)
    }

    /// Internal helper used by [`super::undo::CollabUndoManager`] to delete exact item ID ranges.
    pub(crate) fn delete_item_ranges(&mut self, ranges: &[DeleteOp]) -> TextUpdate {
        let mut emitted = Vec::new();
        let mut changed = false;
        for del in ranges {
            if del.len > 0 && self.apply_delete_op(del) {
                emitted.push(del.clone());
                changed = true;
            }
        }
        if changed {
            self.rebuild_index();
        }
        TextUpdate {
            compaction_epoch: self.compaction_epoch,
            inserts: Vec::new(),
            deletes: emitted,
        }
    }

    // --- Internal Fugue tree operations ---

    fn next_clock_for(&self, actor_id: u64) -> u64 {
        self.max_clocks.get(&actor_id).copied().unwrap_or(0)
    }

    fn has_item(&self, item: ItemId) -> bool {
        self.find_item_block(item.0, item.1).is_some()
    }

    fn find_item_block(&self, actor_id: u64, clock: u64) -> Option<(usize, usize)> {
        let map = self.actor_blocks.get(&actor_id)?;
        let (&start_clock, &idx) = map.range(..=clock).next_back()?;
        let b = &self.blocks[idx];
        if clock < start_clock + b.char_len as u64 {
            Some((idx, (clock - start_clock) as usize))
        } else {
            None
        }
    }

    fn is_fully_integrated(&self, actor_id: u64, start: u64, end: u64) -> bool {
        let mut cursor = start;
        let Some(map) = self.actor_blocks.get(&actor_id) else {
            return false;
        };
        while cursor < end {
            let Some((&b_start, &idx)) = map.range(..=cursor).next_back() else {
                return false;
            };
            let b_end = b_start + self.blocks[idx].char_len as u64;
            if cursor >= b_end {
                return false;
            }
            cursor = b_end;
        }
        true
    }

    fn can_integrate_insert(&self, op: &InsertOp) -> bool {
        match op.parent {
            None => true,
            Some(parent) => self.has_item(parent),
        }
    }

    fn integrate_insert(&mut self, op: InsertOp) -> Result<bool, CrdtError> {
        let char_len = op.text.chars().count();
        if char_len == 0 {
            return Ok(false);
        }
        let op_end = op.id.1 + char_len as u64;
        if self.is_fully_integrated(op.id.0, op.id.1, op_end) {
            return Ok(false);
        }

        // Handle partial overlap (defensive idempotency if a sub-range was already integrated).
        let mut start_char = 0usize;
        while start_char < char_len && self.has_item((op.id.0, op.id.1 + start_char as u64)) {
            start_char += 1;
        }
        if start_char >= char_len {
            return Ok(false);
        }
        let mut end_char = start_char;
        while end_char < char_len && !self.has_item((op.id.0, op.id.1 + end_char as u64)) {
            end_char += 1;
        }
        let start_byte = nth_char_byte_offset(&op.text, start_char);
        let end_byte = nth_char_byte_offset(&op.text, end_char);
        let slice = op.text[start_byte..end_byte].to_owned();
        let actual_clock = op.id.1 + start_char as u64;
        let actual_char_len = end_char - start_char;
        let (actual_parent, actual_side, actual_origin_left) = if start_char == 0 {
            (op.parent, op.side, op.origin_left)
        } else {
            let prev = Some((op.id.0, actual_clock - 1));
            (prev, Side::Right, prev)
        };

        let new_idx = self.blocks.len();
        self.blocks.push(Block {
            actor_id: op.id.0,
            clock: actual_clock,
            origin_left: actual_origin_left,
            origin_right: op.origin_right,
            parent: actual_parent,
            side: actual_side,
            text: slice,
            char_len: actual_char_len,
            deleted: false,
            left_children: Vec::new(),
            right_children: Vec::new(),
        });
        self.actor_blocks
            .entry(op.id.0)
            .or_default()
            .insert(actual_clock, new_idx);
        let entry = self.max_clocks.entry(op.id.0).or_insert(0);
        let block_end = actual_clock + actual_char_len as u64;
        if block_end > *entry {
            *entry = block_end;
        }

        // Attach to parent's left or right child list in deterministic (actor_id, clock) order.
        match actual_parent {
            None => {
                self.insert_sorted_child_root(new_idx);
            }
            Some((p_actor, p_clock)) => {
                let (mut p_idx, p_offset) = self
                    .find_item_block(p_actor, p_clock)
                    .ok_or_else(|| CrdtError::MalformedFrame("missing parent block".into()))?;
                match actual_side {
                    Side::Left => {
                        if p_offset > 0 {
                            p_idx = self.split_block(p_idx, p_offset);
                        }
                        self.insert_sorted_child(p_idx, Side::Left, new_idx);
                    }
                    Side::Right => {
                        let p_len = self.blocks[p_idx].char_len;
                        if p_offset + 1 < p_len {
                            self.split_block(p_idx, p_offset + 1);
                        }
                        self.insert_sorted_child(p_idx, Side::Right, new_idx);
                    }
                }
            }
        }

        // Apply any pending out-of-order deletes targeting this newly inserted range.
        if let Some(pending) = self.pending_deletes.remove(&op.id.0) {
            let mut still_pending = Vec::new();
            for (ds, de) in pending {
                let ov_s = ds.max(actual_clock);
                let ov_e = de.min(block_end);
                if ov_s < ov_e {
                    self.mark_integrated_range_deleted(op.id.0, ov_s, ov_e);
                    if ds < ov_s {
                        still_pending.push((ds, ov_s));
                    }
                    if ov_e < de {
                        still_pending.push((ov_e, de));
                    }
                } else {
                    still_pending.push((ds, de));
                }
            }
            if !still_pending.is_empty() {
                self.pending_deletes.insert(op.id.0, still_pending);
            }
        }

        // If op had more trailing non-integrated chars after an already-integrated middle, handle recursively.
        if end_char < char_len {
            let next_start_byte = nth_char_byte_offset(&op.text, end_char);
            let rest = InsertOp {
                id: (op.id.0, op.id.1 + end_char as u64),
                origin_left: Some((op.id.0, op.id.1 + end_char as u64 - 1)),
                origin_right: op.origin_right,
                parent: Some((op.id.0, op.id.1 + end_char as u64 - 1)),
                side: Side::Right,
                text: op.text[next_start_byte..].to_owned(),
            };
            self.integrate_insert(rest)?;
        }

        Ok(true)
    }

    fn insert_sorted_child_root(&mut self, child_idx: usize) {
        let child_id = self.blocks[child_idx].id();
        let pos = self
            .root_children
            .binary_search_by_key(&child_id, |&idx| self.blocks[idx].id())
            .unwrap_or_else(|p| p);
        self.root_children.insert(pos, child_idx);
    }

    fn insert_sorted_child(&mut self, parent_idx: usize, side: Side, child_idx: usize) {
        let child_id = self.blocks[child_idx].id();
        let pos = {
            let list = match side {
                Side::Left => &self.blocks[parent_idx].left_children,
                Side::Right => &self.blocks[parent_idx].right_children,
            };
            list.binary_search_by_key(&child_id, |&idx| self.blocks[idx].id())
                .unwrap_or_else(|p| p)
        };
        let list = match side {
            Side::Left => &mut self.blocks[parent_idx].left_children,
            Side::Right => &mut self.blocks[parent_idx].right_children,
        };
        list.insert(pos, child_idx);
    }

    /// Splits `block_idx` at `split_chars` (`0 < split_chars < block.char_len`),
    /// keeping `0..split_chars` in `block_idx` and returning the new `right_idx` (`split_chars..`).
    fn split_block(&mut self, block_idx: usize, split_chars: usize) -> usize {
        debug_assert!(split_chars > 0 && split_chars < self.blocks[block_idx].char_len);
        let split_byte = nth_char_byte_offset(&self.blocks[block_idx].text, split_chars);
        let right_text = self.blocks[block_idx].text.split_off(split_byte);
        let actor_id = self.blocks[block_idx].actor_id;
        let left_clock = self.blocks[block_idx].clock;
        let right_clock = left_clock + split_chars as u64;
        let right_char_len = self.blocks[block_idx].char_len - split_chars;
        let deleted = self.blocks[block_idx].deleted;
        let origin_right = self.blocks[block_idx].origin_right;
        let prev_right_children = std::mem::take(&mut self.blocks[block_idx].right_children);
        self.blocks[block_idx].char_len = split_chars;

        let right_idx = self.blocks.len();
        let left_last_id = (actor_id, right_clock - 1);
        self.blocks.push(Block {
            actor_id,
            clock: right_clock,
            origin_left: Some(left_last_id),
            origin_right,
            parent: Some(left_last_id),
            side: Side::Right,
            text: right_text,
            char_len: right_char_len,
            deleted,
            left_children: Vec::new(),
            right_children: prev_right_children,
        });
        self.blocks[block_idx].right_children.push(right_idx);
        self.actor_blocks
            .entry(actor_id)
            .or_default()
            .insert(right_clock, right_idx);
        right_idx
    }

    fn delete_live_byte_range(&mut self, start_byte: usize, end_byte: usize) -> Vec<DeleteOp> {
        let mut ranges: BTreeMap<u64, Vec<(u64, u64)>> = BTreeMap::new();
        let mut pos = self.find_live_order_pos_for_byte(start_byte);
        // Collect target (actor_id, start_clock, end_clock) slices first before splitting.
        let mut targets: Vec<(u64, u64, u64)> = Vec::new();
        while pos < self.order.len() && self.byte_prefix[pos] < end_byte {
            let b = &self.blocks[self.order[pos]];
            if !b.deleted {
                let b_start = self.byte_prefix[pos];
                let b_end = b_start + b.text.len();
                let s_byte = start_byte.saturating_sub(b_start);
                let e_byte = end_byte.min(b_end) - b_start;
                if s_byte < e_byte {
                    let s_chars = b.text[..s_byte].chars().count() as u64;
                    let e_chars = s_chars + b.text[s_byte..e_byte].chars().count() as u64;
                    targets.push((b.actor_id, b.clock + s_chars, b.clock + e_chars));
                }
            }
            pos += 1;
        }
        for (actor_id, s, e) in targets {
            if self.mark_integrated_range_deleted(actor_id, s, e) {
                ranges.entry(actor_id).or_default().push((s, e));
            }
        }
        let mut ops = Vec::new();
        for (actor_id, mut actor_ranges) in ranges {
            coalesce_intervals(&mut actor_ranges);
            for (s, e) in actor_ranges {
                ops.push(DeleteOp {
                    actor_id,
                    start_clock: s,
                    len: e - s,
                });
            }
        }
        ops
    }

    fn apply_delete_op(&mut self, del: &DeleteOp) -> bool {
        let start = del.start_clock;
        let end = del.start_clock + del.len;
        let mut changed = false;

        // Walk through integrated blocks covering [start, end), tracking uncovered gaps.
        let mut cursor = start;
        let mut missing_gaps: Vec<(u64, u64)> = Vec::new();

        while cursor < end {
            let next_block = self.actor_blocks.get(&del.actor_id).and_then(|map| {
                if let Some((&b_start, &idx)) = map.range(..=cursor).next_back()
                    && cursor < b_start + self.blocks[idx].char_len as u64
                {
                    return Some((b_start, idx));
                }
                map.range(cursor..end)
                    .next()
                    .map(|(&b_start, &idx)| (b_start, idx))
            });

            match next_block {
                Some((b_start, idx)) => {
                    if b_start > cursor {
                        missing_gaps.push((cursor, b_start.min(end)));
                        cursor = b_start;
                    }
                    let b_end = b_start + self.blocks[idx].char_len as u64;
                    let ov_end = end.min(b_end);
                    if self.mark_integrated_range_deleted(del.actor_id, cursor, ov_end) {
                        changed = true;
                    }
                    cursor = ov_end;
                }
                None => {
                    missing_gaps.push((cursor, end));
                    break;
                }
            }
        }

        if !missing_gaps.is_empty() {
            let entry = self.pending_deletes.entry(del.actor_id).or_default();
            entry.extend(missing_gaps);
            coalesce_intervals(entry);
        }

        changed
    }

    fn mark_integrated_range_deleted(&mut self, actor_id: u64, start: u64, end: u64) -> bool {
        let mut changed = false;
        let mut cursor = start;
        while cursor < end {
            let Some((mut idx, offset_chars)) = self.find_item_block(actor_id, cursor) else {
                break;
            };
            let b_start = self.blocks[idx].clock;
            let b_len = self.blocks[idx].char_len;
            let b_end = b_start + b_len as u64;
            let ov_end = end.min(b_end);
            if !self.blocks[idx].deleted {
                if offset_chars > 0 {
                    idx = self.split_block(idx, offset_chars);
                }
                let remaining_len = (ov_end - cursor) as usize;
                if remaining_len < self.blocks[idx].char_len {
                    self.split_block(idx, remaining_len);
                }
                self.blocks[idx].deleted = true;
                changed = true;
            }
            cursor = ov_end;
        }
        changed
    }

    fn insert_at_live_byte(
        &mut self,
        actor_id: u64,
        byte_offset: usize,
        replacement: &str,
    ) -> Result<InsertOp, CrdtError> {
        // Rebuild index if blocks were split by a preceding delete in the same replace.
        self.rebuild_index();

        let (origin_left, origin_right, parent, side) = if self.order.is_empty() {
            (None, None, None, Side::Right)
        } else if byte_offset == 0 {
            let first_idx = self.order[0];
            let first_id = self.blocks[first_idx].id();
            (None, Some(first_id), Some(first_id), Side::Left)
        } else {
            // Find the exact live scalar immediately preceding `byte_offset`.
            let prev_char_idx = self.byte_to_char(byte_offset) - 1;
            let pos = self.find_live_order_pos_for_char(prev_char_idx);
            let left_idx = self.order[pos];
            let offset_in_block = prev_char_idx - self.char_prefix[pos];
            // If inserting in the middle of a block, split it first so left_idx ends at prev_char_idx.
            if offset_in_block + 1 < self.blocks[left_idx].char_len {
                let right_half = self.split_block(left_idx, offset_in_block + 1);
                let left_last = (
                    self.blocks[left_idx].actor_id,
                    self.blocks[left_idx].end_clock() - 1,
                );
                let right_first = self.blocks[right_half].id();
                // left_idx now has right_children == [right_half], so new node attaches Left of right_half!
                (
                    Some(left_last),
                    Some(right_first),
                    Some(right_first),
                    Side::Left,
                )
            } else {
                let left_last = (
                    self.blocks[left_idx].actor_id,
                    self.blocks[left_idx].end_clock() - 1,
                );
                let right_neighbor = self
                    .order
                    .get(pos + 1)
                    .map(|&r_idx| self.blocks[r_idx].id());
                // Fugue parent selection rule:
                // If left_idx has no right children, attach as Right child of left_last.
                // Otherwise, right_neighbor is the leftmost descendant of left_idx's right subtree
                // (so right_neighbor has no left children): attach as Left child of right_neighbor.
                if self.blocks[left_idx].right_children.is_empty() {
                    (
                        Some(left_last),
                        right_neighbor,
                        Some(left_last),
                        Side::Right,
                    )
                } else {
                    // left_idx has right children, so right_neighbor is guaranteed Some.
                    let right_id = right_neighbor.unwrap_or(left_last);
                    (Some(left_last), right_neighbor, Some(right_id), Side::Left)
                }
            }
        };

        let clock = self.next_clock_for(actor_id);
        let op = InsertOp {
            id: (actor_id, clock),
            origin_left,
            origin_right,
            parent,
            side,
            text: replacement.to_owned(),
        };
        self.integrate_insert(op.clone())?;
        Ok(op)
    }

    fn rebuild_index(&mut self) {
        enum Visit {
            Enter(usize),
            Emit(usize),
        }

        let n = self.blocks.len();
        self.order.clear();
        self.order.reserve(n);
        self.block_order_pos.resize(n, 0);

        let mut stack = Vec::with_capacity(n.min(1024));
        for &idx in self.root_children.iter().rev() {
            stack.push(Visit::Enter(idx));
        }

        while let Some(step) = stack.pop() {
            match step {
                Visit::Enter(idx) => {
                    let b = &self.blocks[idx];
                    for &c in b.right_children.iter().rev() {
                        stack.push(Visit::Enter(c));
                    }
                    stack.push(Visit::Emit(idx));
                    for &c in b.left_children.iter().rev() {
                        stack.push(Visit::Enter(c));
                    }
                }
                Visit::Emit(idx) => {
                    let pos = self.order.len();
                    self.block_order_pos[idx] = pos;
                    self.order.push(idx);
                }
            }
        }

        self.byte_prefix.clear();
        self.char_prefix.clear();
        self.byte_prefix.reserve(self.order.len() + 1);
        self.char_prefix.reserve(self.order.len() + 1);
        self.byte_prefix.push(0);
        self.char_prefix.push(0);

        let mut live_bytes = 0usize;
        let mut deleted_bytes = 0usize;
        let mut live_chars = 0usize;
        for &idx in &self.order {
            let b = &self.blocks[idx];
            if b.deleted {
                deleted_bytes += b.text.len();
            } else {
                live_bytes += b.live_bytes();
                live_chars += b.live_chars();
            }
            self.byte_prefix.push(live_bytes);
            self.char_prefix.push(live_chars);
        }
        self.total_live_bytes = live_bytes;
        self.total_deleted_bytes = deleted_bytes;
        self.total_live_chars = live_chars;
    }

    fn find_live_order_pos_for_byte(&self, byte_offset: usize) -> usize {
        // First order position `pos` whose live byte range contains `byte_offset`
        // (i.e. byte_prefix[pos] <= byte_offset < byte_prefix[pos + 1]).
        let pos = self.byte_prefix.partition_point(|&v| v <= byte_offset);
        pos.saturating_sub(1)
            .min(self.order.len().saturating_sub(1))
    }

    fn find_live_order_pos_for_char(&self, char_index: usize) -> usize {
        let pos = self.char_prefix.partition_point(|&v| v <= char_index);
        pos.saturating_sub(1)
            .min(self.order.len().saturating_sub(1))
    }

    fn live_item_id_at_char(&self, char_index: usize) -> Option<ItemId> {
        if char_index >= self.total_live_chars {
            return None;
        }
        let pos = self.find_live_order_pos_for_char(char_index);
        let b = &self.blocks[self.order[pos]];
        let offset = (char_index - self.char_prefix[pos]) as u64;
        Some((b.actor_id, b.clock + offset))
    }

    fn validate_live_char_boundary(&self, byte_offset: usize) -> Result<(), CrdtError> {
        if byte_offset == 0 || byte_offset == self.total_live_bytes {
            return Ok(());
        }
        let pos = self.find_live_order_pos_for_byte(byte_offset);
        let b = &self.blocks[self.order[pos]];
        let off = byte_offset - self.byte_prefix[pos];
        if b.text.is_char_boundary(off) {
            Ok(())
        } else {
            Err(CrdtError::InvalidCharBoundary {
                offset: byte_offset,
            })
        }
    }
}

/// Computes minimal UTF-8 byte-range edits `(start_byte, end_byte, replacement)` transforming
/// `old_text` into `new_text`, using `imara-diff` line histogram diffing with char-boundary
/// common prefix/suffix trimming inside each changed hunk.
#[must_use]
pub fn diff_to_byte_edits(old_text: &str, new_text: &str) -> Vec<(usize, usize, String)> {
    use imara_diff::{Algorithm, Diff, InternedInput};

    if old_text == new_text {
        return Vec::new();
    }
    if old_text.is_empty() {
        return vec![(0, 0, new_text.to_owned())];
    }
    if new_text.is_empty() {
        return vec![(0, old_text.len(), String::new())];
    }

    let input = InternedInput::new(old_text, new_text);
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);

    let mut before_offsets = Vec::with_capacity(input.before.len() + 1);
    before_offsets.push(0usize);
    let mut acc = 0usize;
    for &tok in &input.before {
        acc += input.interner[tok].len();
        before_offsets.push(acc);
    }

    let mut after_offsets = Vec::with_capacity(input.after.len() + 1);
    after_offsets.push(0usize);
    acc = 0;
    for &tok in &input.after {
        acc += input.interner[tok].len();
        after_offsets.push(acc);
    }

    let mut edits = Vec::new();
    for hunk in diff.hunks() {
        let mut old_start = before_offsets[hunk.before.start as usize];
        let mut old_end = before_offsets[hunk.before.end as usize];
        let mut new_start = after_offsets[hunk.after.start as usize];
        let mut new_end = after_offsets[hunk.after.end as usize];

        // Trim common Unicode scalar prefix.
        let prefix_bytes =
            common_char_prefix_bytes(&old_text[old_start..old_end], &new_text[new_start..new_end]);
        old_start += prefix_bytes;
        new_start += prefix_bytes;

        // Trim common Unicode scalar suffix.
        let suffix_bytes =
            common_char_suffix_bytes(&old_text[old_start..old_end], &new_text[new_start..new_end]);
        old_end -= suffix_bytes;
        new_end -= suffix_bytes;

        if old_start != old_end || new_start != new_end {
            edits.push((old_start, old_end, new_text[new_start..new_end].to_owned()));
        }
    }
    edits
}

/// Rebases offline client edits (`base_text -> offline_text`) onto a server-compacted
/// [`TextCrdt`] after a compaction-epoch reset (`reset_required == true`).
pub fn rebase_offline_edits(
    base_text: &str,
    offline_text: &str,
    server_compacted: &mut TextCrdt,
    actor_id: u64,
) -> Result<Option<TextUpdate>, CrdtError> {
    validate_no_nul(offline_text)?;
    let edits = diff_to_byte_edits(base_text, offline_text);
    if edits.is_empty() {
        return Ok(None);
    }
    let update = server_compacted.apply_patch_at_base(base_text, &edits, actor_id)?;
    if update.is_empty() {
        Ok(None)
    } else {
        Ok(Some(update))
    }
}

fn map_base_to_live(
    base_pos: usize,
    is_end: bool,
    hunks: &[(usize, usize, String)],
    live_len: usize,
) -> usize {
    let mut delta: isize = 0;
    for (b_start, b_end, rep) in hunks {
        let rep_len = rep.len();
        if base_pos < *b_start {
            break;
        }
        if base_pos == *b_start && *b_start == *b_end {
            // Pure insertion at `base_pos`: keep before or after consistently.
            delta += rep_len as isize;
            continue;
        }
        if base_pos >= *b_end {
            delta += rep_len as isize - (*b_end - *b_start) as isize;
        } else {
            // `base_pos` falls strictly inside a mutated hunk `(b_start..b_end)`.
            let live_hunk_start = (*b_start as isize + delta).max(0) as usize;
            let live_hunk_end = (live_hunk_start + rep_len).min(live_len);
            return if is_end {
                live_hunk_end
            } else {
                live_hunk_start
            };
        }
    }
    ((base_pos as isize + delta).max(0) as usize).min(live_len)
}

fn common_char_prefix_bytes(a: &str, b: &str) -> usize {
    let mut len = 0usize;
    for (ca, cb) in a.chars().zip(b.chars()) {
        if ca != cb {
            break;
        }
        len += ca.len_utf8();
    }
    len
}

fn common_char_suffix_bytes(a: &str, b: &str) -> usize {
    let mut len = 0usize;
    for (ca, cb) in a.chars().rev().zip(b.chars().rev()) {
        if ca != cb {
            break;
        }
        len += ca.len_utf8();
    }
    len
}

fn nth_char_byte_offset(s: &str, n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    s.char_indices().nth(n).map_or(s.len(), |(idx, _)| idx)
}

fn coalesce_intervals(ranges: &mut Vec<(u64, u64)>) {
    if ranges.is_empty() {
        return;
    }
    ranges.sort_unstable();
    let mut write = 0usize;
    for read in 1..ranges.len() {
        let (s, e) = ranges[read];
        if s <= ranges[write].1 {
            ranges[write].1 = ranges[write].1.max(e);
        } else {
            write += 1;
            ranges[write] = (s, e);
        }
    }
    ranges.truncate(write + 1);
}

struct ByteCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> ByteCursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn read_slice(&mut self, len: usize) -> Result<&'a [u8], CrdtError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| CrdtError::MalformedFrame("slice length overflow".into()))?;
        if end > self.bytes.len() {
            return Err(CrdtError::MalformedFrame(
                "unexpected EOF decoding CRDT update".into(),
            ));
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, CrdtError> {
        Ok(self.read_slice(1)?[0])
    }

    fn read_u32(&mut self) -> Result<u32, CrdtError> {
        let s = self.read_slice(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, CrdtError> {
        let s = self.read_slice(8)?;
        Ok(u64::from_le_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    }
}
