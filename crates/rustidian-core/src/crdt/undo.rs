//! Per-user origin-scoped [`CollabUndoManager`] preserving Rustidian's exact
//! 500 ms idle pause / 1000 ms max group span semantics and chronological interleaving
//! with `table_layout` (low ascending `1, 2, ...`) and `deletion_undo` (high descending
//! `u64::MAX - seq`) markers.

use super::{
    CrdtError, ItemId,
    text::{DeleteOp, TextCrdt, TextUpdate},
};
use rustidian_protocol::{AnchorAssoc, RelativeAnchor, RelativeSelection, UndoRedoOutcome};

/// Idle pause threshold (ms) after which a new typing undo group begins.
pub const CAPTURE_TIMEOUT_MS: i64 = 500;

/// Maximum continuous typing duration (ms) spanned by a single undo group.
pub const MAX_GROUP_MS: i64 = 1000;

/// Maximum undo history depth per collaborative tab.
pub const MAX_STACK_DEPTH: usize = 512;

/// Classification of a local user edit used to decide undo group boundaries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalEditKind {
    /// Ordinary incremental typing or single-char deletion (eligible for time grouping).
    Typing,
    /// Clipboard paste (always starts and seals its own undo group).
    Paste,
    /// Formatting command or checkbox toggle (always starts and seals its own undo group).
    Format,
    /// Any other atomic edit that breaks the current typing group.
    Other,
}

#[derive(Clone, Debug)]
struct DeletedSegment {
    anchor: RelativeAnchor,
    text: String,
}

#[derive(Clone, Debug)]
struct CrdtUndoGroup {
    /// CRDT item ID ranges currently live that belong to this group (to be deleted on undo/redo).
    inserted_ranges: Vec<DeleteOp>,
    /// Text segments removed by this group (to be re-inserted at their CRDT anchors on undo/redo).
    deleted_segments: Vec<DeletedSegment>,
    /// Cursor selection before the group began (CRDT-relative).
    cursor_before: RelativeSelection,
    /// Cursor selection after the group finished (CRDT-relative).
    cursor_after: RelativeSelection,
    /// Raw char selection after the last edit in this group (for cursor-jump detection).
    last_selection_after: (usize, usize),
    first_ts_ms: i64,
    last_ts_ms: i64,
    sealed: bool,
}

#[derive(Clone, Debug)]
enum StackEntry {
    CrdtGroup(Box<CrdtUndoGroup>),
    ExternalMarker(u64),
}

/// Per-user, origin-scoped collaborative Undo/Redo manager.
///
/// Tracks exclusively edits performed by `local_actor_id`. Peer edits and `external-fs`
/// updates applied directly to [`TextCrdt`] are never placed on the local undo stack and
/// are never reverted when the local user invokes Undo/Redo.
#[derive(Clone, Debug)]
pub struct CollabUndoManager {
    local_actor_id: u64,
    undo_stack: Vec<StackEntry>,
    redo_stack: Vec<StackEntry>,
}

impl CollabUndoManager {
    #[must_use]
    pub fn new(local_actor_id: u64) -> Self {
        Self {
            local_actor_id,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    #[must_use]
    pub fn local_actor_id(&self) -> u64 {
        self.local_actor_id
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Forces the active typing group to close so the next local edit begins a new undo step.
    pub fn break_group(&mut self) {
        if let Some(StackEntry::CrdtGroup(group)) = self.undo_stack.last_mut() {
            group.sealed = true;
        }
    }

    /// Pushes an interleaved external marker (`table_layout` low ascending `1, 2, ...` or
    /// `deletion_undo` high descending `u64::MAX - seq`) into the unified timeline.
    pub fn push_external_marker(&mut self, marker: u64) {
        self.break_group();
        self.redo_stack.clear();
        self.undo_stack.push(StackEntry::ExternalMarker(marker));
        self.enforce_depth_limit();
    }

    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    /// Applies a local byte-range edit to `doc` under `self.local_actor_id`, records it
    /// into the origin-scoped undo stack honoring Rustidian's 500 ms / 1000 ms grouping
    /// and cursor-jump rules, and returns the resulting [`TextUpdate`] to broadcast.
    #[allow(clippy::too_many_arguments)]
    pub fn record_local_edit(
        &mut self,
        doc: &mut TextCrdt,
        start_byte: usize,
        end_byte: usize,
        replacement: &str,
        selection_before: (usize, usize),
        selection_after: (usize, usize),
        timestamp_ms: i64,
        kind: LocalEditKind,
    ) -> Result<TextUpdate, CrdtError> {
        let cursor_before = RelativeSelection {
            anchor: doc.anchor_from_char(selection_before.0, AnchorAssoc::After),
            head: doc.anchor_from_char(selection_before.1, AnchorAssoc::After),
        };

        // Snapshot exact live items about to be deleted BEFORE applying the replacement.
        let removed_segments = doc.collect_live_segments_in_byte_range(start_byte, end_byte);

        let update =
            doc.apply_local_replace(self.local_actor_id, start_byte, end_byte, replacement)?;
        if update.is_empty() {
            return Ok(update);
        }

        let cursor_after = RelativeSelection {
            anchor: doc.anchor_from_char(selection_after.0, AnchorAssoc::After),
            head: doc.anchor_from_char(selection_after.1, AnchorAssoc::After),
        };

        let mut new_inserted: Vec<DeleteOp> = update
            .inserts
            .iter()
            .filter_map(|op| {
                let len = op.text.chars().count() as u64;
                (len > 0).then_some(DeleteOp {
                    actor_id: op.id.0,
                    start_clock: op.id.1,
                    len,
                })
            })
            .collect();

        let can_merge = kind == LocalEditKind::Typing
            && matches!(self.undo_stack.last(), Some(StackEntry::CrdtGroup(g)) if !g.sealed
                && timestamp_ms.saturating_sub(g.last_ts_ms) <= CAPTURE_TIMEOUT_MS
                && timestamp_ms.saturating_sub(g.first_ts_ms) <= MAX_GROUP_MS
                && timestamp_ms >= g.last_ts_ms
                && g.last_selection_after == selection_before);

        self.redo_stack.clear();

        if can_merge && let Some(StackEntry::CrdtGroup(group)) = self.undo_stack.last_mut() {
            // Cancel out any deleted items that were inserted inside this same undo group
            // (e.g. typing a char and immediately hitting Backspace within 500 ms).
            for (item_id, text) in removed_segments {
                let leftover = subtract_from_inserted(&mut group.inserted_ranges, item_id, &text);
                for (rem_id, rem_text) in leftover {
                    group.deleted_segments.push(DeletedSegment {
                        anchor: RelativeAnchor {
                            item_id: Some(rem_id),
                            assoc: AnchorAssoc::Before,
                        },
                        text: rem_text,
                    });
                }
            }
            group.inserted_ranges.append(&mut new_inserted);
            group.cursor_after = cursor_after;
            group.last_selection_after = selection_after;
            group.last_ts_ms = timestamp_ms;
        } else {
            self.break_group();
            let deleted_segments = removed_segments
                .into_iter()
                .map(|(item_id, text)| DeletedSegment {
                    anchor: RelativeAnchor {
                        item_id: Some(item_id),
                        assoc: AnchorAssoc::Before,
                    },
                    text,
                })
                .collect();
            self.undo_stack
                .push(StackEntry::CrdtGroup(Box::new(CrdtUndoGroup {
                    inserted_ranges: new_inserted,
                    deleted_segments,
                    cursor_before,
                    cursor_after,
                    last_selection_after: selection_after,
                    first_ts_ms: timestamp_ms,
                    last_ts_ms: timestamp_ms,
                    sealed: kind != LocalEditKind::Typing,
                })));
            self.enforce_depth_limit();
        }

        Ok(update)
    }

    /// Reverts only the local user's top undo entry while leaving all remote peer edits intact.
    pub fn undo(&mut self, doc: &mut TextCrdt) -> Option<(Option<TextUpdate>, UndoRedoOutcome)> {
        let entry = self.undo_stack.pop()?;
        match entry {
            StackEntry::ExternalMarker(marker) => {
                self.redo_stack.push(StackEntry::ExternalMarker(marker));
                Some((None, UndoRedoOutcome::ExternalMarker(marker)))
            }
            StackEntry::CrdtGroup(group) => {
                let (inverse_update, redo_group) = self.invert_group(doc, &group, true);
                let sel = (
                    doc.resolve_anchor_to_char(&group.cursor_before.anchor),
                    doc.resolve_anchor_to_char(&group.cursor_before.head),
                );
                self.redo_stack
                    .push(StackEntry::CrdtGroup(Box::new(redo_group)));
                let maybe_update = (!inverse_update.is_empty()).then_some(inverse_update);
                Some((
                    maybe_update,
                    UndoRedoOutcome::TextUpdated {
                        new_text: doc.text(),
                        selection: Some(sel),
                    },
                ))
            }
        }
    }

    /// Re-applies the local user's top redo entry while leaving all remote peer edits intact.
    pub fn redo(&mut self, doc: &mut TextCrdt) -> Option<(Option<TextUpdate>, UndoRedoOutcome)> {
        let entry = self.redo_stack.pop()?;
        match entry {
            StackEntry::ExternalMarker(marker) => {
                self.undo_stack.push(StackEntry::ExternalMarker(marker));
                Some((None, UndoRedoOutcome::ExternalMarker(marker)))
            }
            StackEntry::CrdtGroup(group) => {
                let (inverse_update, undo_group) = self.invert_group(doc, &group, false);
                let sel = (
                    doc.resolve_anchor_to_char(&group.cursor_after.anchor),
                    doc.resolve_anchor_to_char(&group.cursor_after.head),
                );
                self.undo_stack
                    .push(StackEntry::CrdtGroup(Box::new(undo_group)));
                let maybe_update = (!inverse_update.is_empty()).then_some(inverse_update);
                Some((
                    maybe_update,
                    UndoRedoOutcome::TextUpdated {
                        new_text: doc.text(),
                        selection: Some(sel),
                    },
                ))
            }
        }
    }

    fn invert_group(
        &self,
        doc: &mut TextCrdt,
        group: &CrdtUndoGroup,
        is_undo: bool,
    ) -> (TextUpdate, CrdtUndoGroup) {
        let mut combined = TextUpdate {
            compaction_epoch: doc.compaction_epoch(),
            inserts: Vec::new(),
            deletes: Vec::new(),
        };

        // 1. Before deleting this group's inserted items, capture their current live text & anchors
        //    so the opposite operation (redo/undo) can restore them at the exact CRDT positions.
        let mut next_deleted_segments = Vec::new();
        for range in &group.inserted_ranges {
            let start_anchor = RelativeAnchor {
                item_id: Some((range.actor_id, range.start_clock)),
                assoc: AnchorAssoc::Before,
            };
            let end_anchor = RelativeAnchor {
                item_id: Some((range.actor_id, range.start_clock + range.len - 1)),
                assoc: AnchorAssoc::After,
            };
            let s_byte = doc.resolve_anchor_to_byte(&start_anchor);
            let e_byte = doc.resolve_anchor_to_byte(&end_anchor);
            if s_byte < e_byte {
                // Capture ONLY items belonging to this exact DeleteOp range (never peer chars
                // that might have been inserted inside the middle of the range!).
                for (seg_id, seg_text) in doc.collect_live_segments_in_byte_range(s_byte, e_byte) {
                    if seg_id.0 == range.actor_id
                        && seg_id.1 >= range.start_clock
                        && seg_id.1 < range.start_clock + range.len
                    {
                        next_deleted_segments.push(DeletedSegment {
                            anchor: RelativeAnchor {
                                item_id: Some(seg_id),
                                assoc: AnchorAssoc::Before,
                            },
                            text: seg_text,
                        });
                    }
                }
            }
        }

        // Delete ONLY this group's exact item IDs (peer items remain 100% untouched).
        if !group.inserted_ranges.is_empty() {
            let del_update = doc.delete_item_ranges(&group.inserted_ranges);
            combined.deletes.extend(del_update.deletes);
        }

        // 2. Re-insert segments that were deleted by this group in ascending document
        //    tree order so adjacent segments (e.g. grouped keystrokes or backspaces)
        //    always restore in exact left-to-right order.
        let mut ordered_segments: Vec<&DeletedSegment> = group.deleted_segments.iter().collect();
        ordered_segments.sort_by_key(|seg| doc.anchor_tree_order_key(&seg.anchor));
        let mut next_inserted_ranges = Vec::new();
        for seg in ordered_segments {
            let insert_byte = doc.resolve_anchor_to_byte(&seg.anchor);
            if let Ok(ins_update) =
                doc.apply_local_replace(self.local_actor_id, insert_byte, insert_byte, &seg.text)
            {
                for op in &ins_update.inserts {
                    let len = op.text.chars().count() as u64;
                    if len > 0 {
                        next_inserted_ranges.push(DeleteOp {
                            actor_id: op.id.0,
                            start_clock: op.id.1,
                            len,
                        });
                    }
                }
                combined.inserts.extend(ins_update.inserts);
            }
        }

        let flipped = CrdtUndoGroup {
            inserted_ranges: next_inserted_ranges,
            deleted_segments: next_deleted_segments,
            cursor_before: group.cursor_before.clone(),
            cursor_after: group.cursor_after.clone(),
            last_selection_after: group.last_selection_after,
            first_ts_ms: group.first_ts_ms,
            last_ts_ms: group.last_ts_ms,
            sealed: true,
        };
        let _ = is_undo;
        (combined, flipped)
    }

    fn enforce_depth_limit(&mut self) {
        if self.undo_stack.len() > MAX_STACK_DEPTH {
            let excess = self.undo_stack.len() - MAX_STACK_DEPTH;
            self.undo_stack.drain(..excess);
        }
    }
}

/// Removes any portion of `(item_id, text)` that overlaps `inserted_ranges`, returning
/// only the remaining sub-segments that did NOT originate inside the current undo group.
fn subtract_from_inserted(
    inserted: &mut Vec<DeleteOp>,
    item_id: ItemId,
    text: &str,
) -> Vec<(ItemId, String)> {
    let char_offsets: Vec<usize> = text
        .char_indices()
        .map(|(b, _)| b)
        .chain(std::iter::once(text.len()))
        .collect();
    let total_chars = char_offsets.len().saturating_sub(1);
    if total_chars == 0 {
        return Vec::new();
    }
    let actor = item_id.0;
    let del_start = item_id.1;
    let del_end = del_start + total_chars as u64;

    let mut cancelled = vec![false; total_chars];
    let mut updated_inserted = Vec::with_capacity(inserted.len());

    for op in inserted.drain(..) {
        if op.actor_id != actor {
            updated_inserted.push(op);
            continue;
        }
        let op_start = op.start_clock;
        let op_end = op_start + op.len;
        let ov_s = del_start.max(op_start);
        let ov_e = del_end.min(op_end);
        if ov_s < ov_e {
            for c in ov_s..ov_e {
                cancelled[(c - del_start) as usize] = true;
            }
            if op_start < ov_s {
                updated_inserted.push(DeleteOp {
                    actor_id: actor,
                    start_clock: op_start,
                    len: ov_s - op_start,
                });
            }
            if ov_e < op_end {
                updated_inserted.push(DeleteOp {
                    actor_id: actor,
                    start_clock: ov_e,
                    len: op_end - ov_e,
                });
            }
        } else {
            updated_inserted.push(op);
        }
    }
    *inserted = updated_inserted;

    let mut leftover = Vec::new();
    let mut i = 0;
    while i < total_chars {
        if cancelled[i] {
            i += 1;
            continue;
        }
        let run_start = i;
        while i < total_chars && !cancelled[i] {
            i += 1;
        }
        let slice = &text[char_offsets[run_start]..char_offsets[i]];
        leftover.push(((actor, del_start + run_start as u64), slice.to_owned()));
    }
    leftover
}
