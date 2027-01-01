//! Comprehensive tests for the deterministic collaborative CRDT engine:
//! - Randomized Strong Eventual Consistency (SEC) across 3–5 concurrent actors with
//!   Unicode, emoji, CJK, CRLF/LF, shuffled, delayed, and duplicated delivery.
//! - Non-interleaving concurrent typing at the same index.
//! - RelativeAnchor cursor pinning across multi-byte insertions and deletions.
//! - External-FS `imara-diff` ingestion preserving concurrent in-memory peer edits.
//! - HTTP/MCP `apply_patch_at_base` surgical alignment.
//! - Compaction + offline rebase (`reset_required == true`).
//! - Per-user origin-scoped `CollabUndoManager` (500ms/1000ms grouping, cursor jumps,
//!   interleaved `table_layout` & `deletion_undo` markers, peer isolation).
//! - Excalidraw hybrid LWW-Map CRDT (concurrent element edits, tombstones, viewport
//!   exclusion, `.excalidraw.md` surrounding Markdown).
//! - WAL crash-recovery truncation, CRC32 validation, 0700/0600 permissions, bounded
//!   in-place compaction, and malicious/oversized frame decode rejection (zero panics).

use super::{
    CAPTURE_TIMEOUT_MS, COLLAB_WIRE_MAGIC, CollabUndoManager, CollabWal, CrdtError,
    EXCLUDED_VIEWPORT_KEYS, ExcalidrawCrdt, LocalEditKind, MAX_GROUP_MS, MAX_UPDATE_BYTES,
    TextCrdt, TextUpdate, WalFrame, WalHeader, diff_to_byte_edits, rebase_offline_edits,
};
use rustidian_protocol::{AnchorAssoc, RelativeAnchor, UndoRedoOutcome};
use std::fs::{self, OpenOptions};
use std::io::Write;

/// Deterministic PRNG helper (seeded `fastrand`) for reproducible fuzzing.
fn random_char_slice(rng: &mut fastrand::Rng) -> &'static str {
    const TOKENS: &[&str] = &[
        "a",
        "b",
        " ",
        "\n",
        "\r\n",
        "hello",
        "world",
        "🚀",
        "日本語",
        "é",
        "—",
        "## ",
        "- [x] ",
        "αβγ",
        "👨‍👩‍👧‍👦",
    ];
    TOKENS[rng.usize(..TOKENS.len())]
}

#[test]
fn sec_randomized_five_actors_shuffled_and_duplicated_delivery() {
    for seed in 1u64..=12 {
        let mut rng = fastrand::Rng::with_seed(seed * 0x9E37_79B9);
        let initial = "# Roadmap\r\n\r\nParagraph 1 🚀\n日本語テスト\nEnd.\n";
        let num_actors = 3 + rng.usize(..=2); // 3 to 5 concurrent actors
        let mut replicas: Vec<TextCrdt> = (0..num_actors)
            .map(|_| TextCrdt::seed_from_text(initial, 1).expect("seed"))
            .collect();
        let mut all_updates: Vec<Vec<u8>> = Vec::new();

        // Each actor performs concurrent local edits in rounds, occasionally exchanging
        // partial subsets of updates out of order so causal graphs branch deeply.
        for round in 0..8 {
            for (idx, replica) in replicas.iter_mut().enumerate() {
                let actor_id = (idx + 1) as u64;
                let ops_this_round = 1 + rng.usize(..=4);
                for _ in 0..ops_this_round {
                    let len_chars = replica.len_chars();
                    let start_c = if len_chars == 0 {
                        0
                    } else {
                        rng.usize(..=len_chars)
                    };
                    let del_len = if start_c < len_chars && rng.bool() {
                        rng.usize(..=(len_chars - start_c).min(6))
                    } else {
                        0
                    };
                    let end_c = start_c + del_len;
                    let start_b = replica.char_to_byte(start_c);
                    let end_b = replica.char_to_byte(end_c);
                    let ins = if rng.bool() || del_len == 0 {
                        random_char_slice(&mut rng)
                    } else {
                        ""
                    };
                    let upd = replica
                        .apply_local_replace(actor_id, start_b, end_b, ins)
                        .expect("local replace");
                    if !upd.is_empty() {
                        all_updates.push(TextCrdt::encode_update_bytes(&upd));
                    }
                }
            }

            // Deliver a random partial shuffled subset to random replicas mid-flight.
            if round % 2 == 1 && !all_updates.is_empty() {
                for replica in &mut replicas {
                    let deliver_n = rng.usize(1..=all_updates.len().min(12));
                    for _ in 0..deliver_n {
                        let raw = &all_updates[rng.usize(..all_updates.len())];
                        let decoded =
                            TextCrdt::decode_update_bytes(raw, MAX_UPDATE_BYTES).expect("decode");
                        replica.apply_update(&decoded).expect("apply partial");
                    }
                }
            }
        }

        // Now deliver ALL updates (plus duplicates!) to EVERY replica in a DIFFERENT random order.
        for replica in &mut replicas {
            let mut delivery = all_updates.clone();
            // Duplicate 25% of frames to verify idempotency.
            for i in (0..all_updates.len()).step_by(4) {
                delivery.push(all_updates[i].clone());
            }
            rng.shuffle(&mut delivery);
            for raw in &delivery {
                let decoded = TextCrdt::decode_update_bytes(raw, MAX_UPDATE_BYTES).expect("decode");
                replica.apply_update(&decoded).expect("apply full");
            }
        }

        let canonical = replicas[0].text();
        assert!(!canonical.as_bytes().contains(&0));
        for (i, replica) in replicas.iter().enumerate() {
            assert_eq!(
                replica.text().as_bytes(),
                canonical.as_bytes(),
                "seed={seed}: replica {i} diverged from replica 0"
            );
            assert_eq!(replica.len_bytes(), canonical.len());
            assert_eq!(replica.len_chars(), canonical.chars().count());
            assert_eq!(replica.state_vector(), replicas[0].state_vector());
        }

        // Fresh replica syncing via state-vector diff must also converge identically.
        let mut late_joiner = TextCrdt::seed_from_text(initial, 1).expect("late seed");
        let sv_bytes = late_joiner.encode_state_vector();
        let remote_sv = TextCrdt::decode_state_vector(&sv_bytes).expect("decode sv");
        let diff = replicas[0].encode_diff_since(&remote_sv);
        let diff_bytes = TextCrdt::encode_update_bytes(&diff);
        let decoded_diff =
            TextCrdt::decode_update_bytes(&diff_bytes, MAX_UPDATE_BYTES).expect("decode diff");
        late_joiner.apply_update(&decoded_diff).expect("apply diff");
        assert_eq!(late_joiner.text().as_bytes(), canonical.as_bytes());
    }
}

#[test]
fn concurrent_typing_at_same_index_never_interleaves() {
    let base = "Start End";
    let mut alice = TextCrdt::seed_from_text(base, 1).expect("alice seed");
    let mut bob = TextCrdt::seed_from_text(base, 1).expect("bob seed");

    // Both Alice (actor 1) and Bob (actor 2) type word-by-word, one character at a time,
    // concurrently at byte offset 6 (right between "Start " and "End").
    let alice_word = "ALICE_WORD ";
    let bob_word = "BOB_TEXT ";

    let mut alice_ops = Vec::new();
    let mut pos = 6;
    for ch in alice_word.chars() {
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        let u = alice.apply_local_replace(1, pos, pos, s).expect("alice ch");
        pos += s.len();
        alice_ops.push(u);
    }

    let mut bob_ops = Vec::new();
    let mut pos = 6;
    for ch in bob_word.chars() {
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        let u = bob.apply_local_replace(2, pos, pos, s).expect("bob ch");
        pos += s.len();
        bob_ops.push(u);
    }

    // Interleave network delivery char-by-char (Alice[0], Bob[0], Alice[1], Bob[1], ...).
    let max_len = alice_ops.len().max(bob_ops.len());
    for i in 0..max_len {
        if let Some(u) = bob_ops.get(i) {
            alice.apply_update(u).expect("alice <- bob");
        }
        if let Some(u) = alice_ops.get(i) {
            bob.apply_update(u).expect("bob <- alice");
        }
    }

    assert_eq!(alice.text(), bob.text());
    // Deterministic tie-break by actor_id ascending: actor 1 ("ALICE_WORD ") precedes actor 2 ("BOB_TEXT ").
    assert_eq!(alice.text(), "Start ALICE_WORD BOB_TEXT End");
}

#[test]
fn relative_anchor_pins_cursor_across_concurrent_multibyte_inserts_and_deletes() {
    let base = "Header\n\nParagraph 1\n\nParagraph 2: Bob edits here.\n";
    let mut alice = TextCrdt::seed_from_text(base, 1).expect("alice");
    let mut bob = TextCrdt::seed_from_text(base, 1).expect("bob");

    let bob_byte = base.find("Bob edits").expect("Bob edits");
    let bob_char = bob.byte_to_char(bob_byte);
    let anchor_after = bob.anchor_from_byte(bob_byte, AnchorAssoc::After);
    let anchor_before = bob.anchor_from_char(bob_char, AnchorAssoc::Before);
    assert_eq!(bob.resolve_anchor_to_byte(&anchor_after), bob_byte);
    assert_eq!(bob.resolve_anchor_to_char(&anchor_before), bob_char);

    // Alice inserts 400+ chars (including multi-byte emoji and Japanese) at top of document.
    let prefix_insert = format!("{}🚀日本語\n", "x".repeat(400));
    let u = alice
        .apply_local_replace(1, 0, 0, &prefix_insert)
        .expect("alice insert");
    bob.apply_update(&u).expect("bob apply");

    let expected_byte = bob_byte + prefix_insert.len();
    let expected_char = bob_char + prefix_insert.chars().count();
    assert_eq!(bob.resolve_anchor_to_byte(&anchor_after), expected_byte);
    assert_eq!(bob.resolve_anchor_to_char(&anchor_after), expected_char);
    assert_eq!(bob.resolve_anchor_to_byte(&anchor_before), expected_byte);
    assert_eq!(bob.resolve_anchor_to_char(&anchor_before), expected_char);
    assert!(bob.text()[expected_byte..].starts_with("Bob edits"));

    // Now Alice inserts right AT Bob's position: `Before` shifts right with "Bob", `After` stays left.
    let at_bob_upd = alice
        .apply_local_replace(1, expected_byte, expected_byte, "NEW ")
        .expect("alice at bob");
    bob.apply_update(&at_bob_upd).expect("bob apply at bob");
    assert_eq!(bob.resolve_anchor_to_byte(&anchor_after), expected_byte);
    assert_eq!(
        bob.resolve_anchor_to_byte(&anchor_before),
        expected_byte + 4
    );

    // Unknown anchor resolves safely to 0 without panicking.
    let unknown = RelativeAnchor {
        item_id: Some((999, 999)),
        assoc: AnchorAssoc::After,
    };
    assert_eq!(bob.resolve_anchor_to_byte(&unknown), 0);
    assert_eq!(bob.resolve_anchor_to_char(&unknown), 0);
}

#[test]
fn external_fs_imara_diff_preserves_concurrent_unflushed_peer_edits() {
    let materialized =
        "# Note\n\n## Section 1\nOriginal 1\n\n## Section 2\nBody 2\n\n## Section 3\nOriginal 3\n";
    let mut room = TextCrdt::seed_from_text(materialized, 1).expect("seed");
    let mut peer = room.clone();

    // Peer edits Section 3 in-memory (not yet flushed to disk).
    let s3_end = materialized.len();
    let peer_upd = peer
        .apply_local_replace(10, s3_end, s3_end, "Peer addition in §3.\n")
        .expect("peer edit");
    room.apply_update(&peer_upd).expect("room <- peer");

    // External tool (e.g. git pull / vim) edits Section 1 directly on disk.
    let disk_text = "# Note\n\n## Section 1\nUpdated by git pull!\n\n## Section 2\nBody 2\n\n## Section 3\nOriginal 3\n";
    let ext_upd = room
        .ingest_external_text(materialized, disk_text)
        .expect("ingest external")
        .expect("non-empty external update");

    // Broadcast external-fs update to peer.
    peer.apply_update(&ext_upd).expect("peer <- external-fs");

    let expected = "# Note\n\n## Section 1\nUpdated by git pull!\n\n## Section 2\nBody 2\n\n## Section 3\nOriginal 3\nPeer addition in §3.\n";
    assert_eq!(room.text(), expected);
    assert_eq!(peer.text(), expected);

    // Surgical HTTP/MCP patch against the original base_text merges cleanly into live room too.
    let s2_pos = materialized.find("Body 2").expect("Body 2");
    let patch_upd = room
        .apply_patch_at_base(
            materialized,
            &[(s2_pos, s2_pos + "Body 2".len(), "Patched §2 by MCP".into())],
            42,
        )
        .expect("patch at base");
    peer.apply_update(&patch_upd).expect("peer <- patch");
    assert_eq!(room.text(), peer.text());
    assert!(room.text().contains("Updated by git pull!"));
    assert!(room.text().contains("Patched §2 by MCP"));
    assert!(room.text().contains("Peer addition in §3."));

    // Minimal diff helper trims common prefix/suffix inside single changed line.
    let tiny = diff_to_byte_edits("hello brave world", "hello bold world");
    assert_eq!(tiny, vec![(7, 11, "old".to_owned())]);
}

#[test]
fn compaction_and_offline_rebase_preserves_both_remote_and_offline_edits() {
    let base = "Line 1\nLine 2\nLine 3\n";
    let mut server = TextCrdt::seed_from_text(base, 1).expect("server seed");
    let mut offline_client = TextCrdt::seed_from_text(base, 1).expect("offline seed");

    // Server accumulates churn and deletes so tombstone ratio climbs.
    let u1 = server
        .apply_local_replace(2, 0, 6, "Line 1 (remote churn)")
        .expect("remote edit 1");
    let _ = u1;
    server
        .apply_local_replace(2, 0, 21, "Line 1 (remote final)")
        .expect("remote edit 2");
    assert!(server.tombstone_ratio() > 0.25);

    // Server compacts: epoch increments 1 -> 2, tombstones drop to 0.0, live UTF-8 preserved.
    let pre_compact_text = server.text();
    let (mut compacted, snapshot) = server.compact();
    assert_eq!(compacted.compaction_epoch(), 2);
    assert_eq!(compacted.tombstone_ratio(), 0.0);
    assert_eq!(compacted.text(), pre_compact_text);
    assert_eq!(snapshot.compaction_epoch, 2);

    // Meanwhile, offline client edited Line 3 while disconnected.
    let l3_end = offline_client.len_bytes();
    offline_client
        .apply_local_replace(7, l3_end - 1, l3_end - 1, " [offline edit]")
        .expect("offline edit");
    let offline_text = offline_client.text();

    // Client reconnects, receives `reset_required == true` + compacted snapshot, and rebases.
    let mut rebased_client = TextCrdt::new(2);
    rebased_client
        .apply_update(&snapshot)
        .expect("load snapshot");
    let rebased_upd = rebase_offline_edits(base, &offline_text, &mut rebased_client, 7)
        .expect("rebase")
        .expect("non-empty rebased update");

    compacted
        .apply_update(&rebased_upd)
        .expect("server <- rebased");

    let expected = "Line 1 (remote final)\nLine 2\nLine 3 [offline edit]\n";
    assert_eq!(rebased_client.text(), expected);
    assert_eq!(compacted.text(), expected);
}

#[test]
fn collab_undo_manager_isolates_peers_groups_timing_and_interleaves_markers() {
    let base = "Intro: ";
    let mut alice_doc = TextCrdt::seed_from_text(base, 1).expect("alice doc");
    let mut bob_doc = TextCrdt::seed_from_text(base, 1).expect("bob doc");
    let mut alice_undo = CollabUndoManager::new(1);

    // Alice types "Hi" quickly within 500ms -> grouped into ONE undo step.
    let u1 = alice_undo
        .record_local_edit(
            &mut alice_doc,
            7,
            7,
            "H",
            (7, 7),
            (8, 8),
            1000,
            LocalEditKind::Typing,
        )
        .expect("H");
    bob_doc.apply_update(&u1).expect("bob <- H");

    let u2 = alice_undo
        .record_local_edit(
            &mut alice_doc,
            8,
            8,
            "i",
            (8, 8),
            (9, 9),
            1000 + CAPTURE_TIMEOUT_MS - 100,
            LocalEditKind::Typing,
        )
        .expect("i");
    bob_doc.apply_update(&u2).expect("bob <- i");

    // Push a table_layout marker (low ascending: 1) into Alice's timeline.
    alice_undo.push_external_marker(1);

    // Bob concurrently types " [Bob]" at end -> ignored by Alice's undo manager!
    let bob_u = bob_doc
        .apply_local_replace(2, bob_doc.len_bytes(), bob_doc.len_bytes(), " [Bob]")
        .expect("bob edit");
    alice_doc.apply_update(&bob_u).expect("alice <- bob");

    // Alice types "!" after pause > 500ms (and after marker), forming a second undo group.
    let insert_pos = alice_doc.len_bytes();
    let insert_char = alice_doc.len_chars();
    let u3 = alice_undo
        .record_local_edit(
            &mut alice_doc,
            insert_pos,
            insert_pos,
            "!",
            (insert_char, insert_char),
            (insert_char + 1, insert_char + 1),
            1000 + MAX_GROUP_MS + 600,
            LocalEditKind::Typing,
        )
        .expect("!");
    bob_doc.apply_update(&u3).expect("bob <- !");

    // Push a deletion_undo marker (high descending: u64::MAX - 1).
    let del_marker = u64::MAX - 1;
    alice_undo.push_external_marker(del_marker);

    assert_eq!(alice_doc.text(), "Intro: Hi [Bob]!");
    assert_eq!(bob_doc.text(), "Intro: Hi [Bob]!");

    // Undo #1: pops deletion_undo marker first (chronological order!).
    let (upd, outcome) = alice_undo.undo(&mut alice_doc).expect("undo 1");
    assert!(upd.is_none());
    assert_eq!(outcome, UndoRedoOutcome::ExternalMarker(del_marker));

    // Undo #2: reverts ONLY Alice's "!", preserving Bob's " [Bob]".
    let (upd, outcome) = alice_undo.undo(&mut alice_doc).expect("undo 2");
    bob_doc
        .apply_update(upd.as_ref().expect("undo delta"))
        .expect("bob <- undo 2");
    assert_eq!(alice_doc.text(), "Intro: Hi [Bob]");
    assert_eq!(bob_doc.text(), "Intro: Hi [Bob]");
    assert!(matches!(outcome, UndoRedoOutcome::TextUpdated { .. }));

    // Undo #3: pops table_layout marker `1`.
    let (upd, outcome) = alice_undo.undo(&mut alice_doc).expect("undo 3");
    assert!(upd.is_none());
    assert_eq!(outcome, UndoRedoOutcome::ExternalMarker(1));

    // Undo #4: reverts ONLY Alice's grouped "Hi", Bob's " [Bob]" STILL intact!
    let (upd, outcome) = alice_undo.undo(&mut alice_doc).expect("undo 4");
    bob_doc
        .apply_update(upd.as_ref().expect("undo 4 delta"))
        .expect("bob <- undo 4");
    assert_eq!(alice_doc.text(), "Intro:  [Bob]");
    assert_eq!(bob_doc.text(), "Intro:  [Bob]");
    assert_eq!(
        outcome,
        UndoRedoOutcome::TextUpdated {
            new_text: "Intro:  [Bob]".into(),
            selection: Some((7, 7)),
        }
    );
    assert!(!alice_undo.can_undo());
    assert!(alice_undo.can_redo());

    // Redo #1: restores Alice's "Hi" without harming Bob's " [Bob]".
    let (upd, outcome) = alice_undo.redo(&mut alice_doc).expect("redo 1");
    bob_doc
        .apply_update(upd.as_ref().expect("redo 1 delta"))
        .expect("bob <- redo 1");
    assert_eq!(alice_doc.text(), "Intro: Hi [Bob]");
    assert_eq!(bob_doc.text(), "Intro: Hi [Bob]");
    assert!(matches!(outcome, UndoRedoOutcome::TextUpdated { .. }));

    // Redo #2: table_layout marker `1`.
    let (upd, outcome) = alice_undo.redo(&mut alice_doc).expect("redo 2");
    assert!(upd.is_none());
    assert_eq!(outcome, UndoRedoOutcome::ExternalMarker(1));

    // Redo #3: restores Alice's "!".
    let (upd, _) = alice_undo.redo(&mut alice_doc).expect("redo 3");
    bob_doc
        .apply_update(upd.as_ref().expect("redo 3 delta"))
        .expect("bob <- redo 3");
    assert_eq!(alice_doc.text(), "Intro: Hi [Bob]!");
    assert_eq!(bob_doc.text(), "Intro: Hi [Bob]!");

    // Redo #4: deletion_undo marker.
    let (upd, outcome) = alice_undo.redo(&mut alice_doc).expect("redo 4");
    assert!(upd.is_none());
    assert_eq!(outcome, UndoRedoOutcome::ExternalMarker(del_marker));
}

#[test]
fn collab_undo_breaks_on_max_group_span_and_cursor_jump_and_handles_local_deletes() {
    let mut doc = TextCrdt::seed_from_text("abcdef", 1).expect("seed");
    let mut undo = CollabUndoManager::new(1);

    // Continuous typing crossing 1000ms max group span breaks into 2 groups.
    undo.record_local_edit(
        &mut doc,
        6,
        6,
        "1",
        (6, 6),
        (7, 7),
        0,
        LocalEditKind::Typing,
    )
    .unwrap();
    undo.record_local_edit(
        &mut doc,
        7,
        7,
        "2",
        (7, 7),
        (8, 8),
        400,
        LocalEditKind::Typing,
    )
    .unwrap();
    undo.record_local_edit(
        &mut doc,
        8,
        8,
        "3",
        (8, 8),
        (9, 9),
        800,
        LocalEditKind::Typing,
    )
    .unwrap();
    // 1200 - 0 > 1000ms => new group!
    undo.record_local_edit(
        &mut doc,
        9,
        9,
        "4",
        (9, 9),
        (10, 10),
        1200,
        LocalEditKind::Typing,
    )
    .unwrap();
    assert_eq!(doc.text(), "abcdef1234");

    // Undo removes "4", leaving "abcdef123".
    undo.undo(&mut doc).unwrap();
    assert_eq!(doc.text(), "abcdef123");

    // Undo removes "123", leaving "abcdef".
    undo.undo(&mut doc).unwrap();
    assert_eq!(doc.text(), "abcdef");

    // Local deletion followed by peer edit followed by Undo restores ONLY deleted span.
    undo.record_local_edit(
        &mut doc,
        2,
        4,
        "",
        (2, 4),
        (2, 2),
        2000,
        LocalEditKind::Other,
    )
    .unwrap();
    assert_eq!(doc.text(), "abef");
    // Peer inserts "ZZ" at start.
    doc.apply_local_replace(2, 0, 0, "ZZ").unwrap();
    assert_eq!(doc.text(), "ZZabef");
    // Local Undo restores "cd" in the exact original spot between "ab" and "ef"!
    undo.undo(&mut doc).unwrap();
    assert_eq!(doc.text(), "ZZabcdef");
    // Local Redo deletes "cd" again, leaving "ZZ" untouched!
    undo.redo(&mut doc).unwrap();
    assert_eq!(doc.text(), "ZZabef");
}

#[test]
fn excalidraw_lww_map_converges_excludes_viewport_keys_and_preserves_markdown() {
    let source = "---\nexcalidraw-plugin: parsed\n---\n# Text Elements\nNotes here\n# Drawing\n```json\n{\n  \"type\": \"excalidraw\",\n  \"version\": 2,\n  \"elements\": [\n    {\"id\": \"e1\", \"type\": \"rectangle\", \"x\": 10, \"version\": 1, \"versionNonce\": 100, \"isDeleted\": false},\n    {\"id\": \"e2\", \"type\": \"ellipse\", \"x\": 20, \"version\": 1, \"versionNonce\": 200, \"isDeleted\": false}\n  ],\n  \"appState\": {\n    \"viewBackgroundColor\": \"#ffffff\",\n    \"scrollX\": 999,\n    \"scrollY\": 888,\n    \"zoom\": {\"value\": 2.0},\n    \"selectedElementIds\": {\"e1\": true},\n    \"activeTool\": {\"type\": \"selection\"}\n  },\n  \"files\": {}\n}\n```\n%%\n";

    let mut alice = ExcalidrawCrdt::seed_from_source(true, source, 1).expect("alice seed");
    let mut bob = ExcalidrawCrdt::seed_from_source(true, source, 1).expect("bob seed");

    // Viewport keys must be excluded from shared appState immediately upon seeding.
    for key in EXCLUDED_VIEWPORT_KEYS {
        assert!(
            !alice.app_state_shared().contains_key(*key),
            "viewport key {key} leaked into app_state_shared"
        );
    }
    assert_eq!(
        alice.app_state_shared().get("viewBackgroundColor"),
        Some(&serde_json::json!("#ffffff"))
    );

    // Alice (actor 1) updates e1 to version 2 (nonce 500) and adds e3 + file f1 + changes background.
    let alice_scene = serde_json::json!({
        "elements": [
            {"id": "e1", "type": "rectangle", "x": 111, "version": 2, "versionNonce": 500, "isDeleted": false},
            {"id": "e2", "type": "ellipse", "x": 20, "version": 1, "versionNonce": 200, "isDeleted": false},
            {"id": "e3", "type": "text", "text": "Alice", "version": 1, "versionNonce": 1, "isDeleted": false}
        ],
        "appState": {
            "viewBackgroundColor": "#f0f0f0",
            "scrollX": 12345,
            "zoom": {"value": 3.5}
        },
        "files": {
            "f1": {"mimeType": "image/png", "dataURL": "data:image/png;base64,AA=="}
        }
    })
    .to_string();
    let alice_delta = alice
        .apply_local_scene_json(1, &alice_scene)
        .expect("alice scene");

    // Concurrently Bob (actor 2) updates e1 to version 2 with HIGHER nonce 900 (so Bob wins LWW!),
    // deletes e2 (absent -> tombstone version 2), and keeps his own viewport scrollY.
    let bob_scene = serde_json::json!({
        "elements": [
            {"id": "e1", "type": "rectangle", "x": 222, "version": 2, "versionNonce": 900, "isDeleted": false}
        ],
        "appState": {
            "viewBackgroundColor": "#ffffff",
            "scrollY": -555
        },
        "files": {}
    })
    .to_string();
    let bob_delta = bob
        .apply_local_scene_json(2, &bob_scene)
        .expect("bob scene");

    // Also edit surrounding Markdown concurrently on Alice's side.
    let mut alice_full = alice_delta;
    let md_upd = alice
        .surrounding_markdown_mut()
        .expect("md crdt")
        .apply_local_replace(1, 0, 0, "<!-- collab -->\n")
        .expect("md edit");
    alice_full.markdown_update = Some(md_upd);

    // Exchange via wire-encoded bytes in opposite orders.
    let a_bytes = ExcalidrawCrdt::encode_update_bytes(&alice_full);
    let b_bytes = ExcalidrawCrdt::encode_update_bytes(&bob_delta);
    let a_dec = ExcalidrawCrdt::decode_update_bytes(&a_bytes, MAX_UPDATE_BYTES).expect("dec a");
    let b_dec = ExcalidrawCrdt::decode_update_bytes(&b_bytes, MAX_UPDATE_BYTES).expect("dec b");

    alice.apply_update(&b_dec).expect("alice <- bob");
    bob.apply_update(&a_dec).expect("bob <- alice");

    // Both replicas must converge deterministically to bit-identical serialized `.excalidraw.md`!
    let a_out = alice.serialize().expect("alice ser");
    let b_out = bob.serialize().expect("bob ser");
    assert_eq!(a_out, b_out);
    assert!(a_out.starts_with("<!-- collab -->\n---\nexcalidraw-plugin: parsed\n---"));
    assert!(a_out.ends_with("```\n%%\n"));

    // Verify LWW winner on e1 (Bob's nonce 900 > Alice's nonce 500), tombstone on e2, e3 present, f1 present.
    assert_eq!(alice.elements()["e1"].data["x"], serde_json::json!(222));
    assert!(alice.elements()["e2"].is_deleted);
    assert_eq!(
        alice.elements()["e2"].data["isDeleted"],
        serde_json::json!(true)
    );
    assert!(alice.elements().contains_key("e3"));
    assert!(alice.files().contains_key("f1"));
    for key in EXCLUDED_VIEWPORT_KEYS {
        assert!(!alice.app_state_shared().contains_key(*key));
    }

    // State-vector diff sync to a third fresh replica must converge identically.
    let mut charlie = ExcalidrawCrdt::seed_from_source(true, source, 1).expect("charlie");
    let sv_bytes = charlie.encode_state_vector();
    let sv = ExcalidrawCrdt::decode_state_vector(&sv_bytes).expect("sv");
    let diff = alice.encode_diff_since(&sv);
    charlie.apply_update(&diff).expect("charlie apply diff");
    assert_eq!(charlie.serialize().expect("charlie ser"), a_out);
}

#[test]
fn wal_crash_recovery_truncation_permissions_and_in_place_compaction() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let wal_dir = tmp.path().join("collab-wal").join("vault1");
    let wal_path = wal_dir.join("doc1.wal");

    let base_text = "Hello offline world\n";
    let mut doc = TextCrdt::seed_from_text(base_text, 1).expect("seed");
    let header = WalHeader {
        format_version: 1,
        path: "Notes/Offline.md".into(),
        doc_id: "doc_01".into(),
        compaction_epoch: 1,
        base_sha256: "deadbeef".into(),
        base_state_vector: doc.encode_state_vector(),
        base_text: base_text.into(),
    };

    let mut wal = CollabWal::create(&wal_path, header.clone()).expect("create wal");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = fs::metadata(&wal_dir)
            .expect("dir meta")
            .permissions()
            .mode()
            & 0o777;
        let file_mode = fs::metadata(&wal_path)
            .expect("file meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "WAL directory must have 0700 permissions");
        assert_eq!(file_mode, 0o600, "WAL file must have 0600 permissions");
    }

    let u1 = doc.apply_local_replace(5, 20, 20, "Edit 1\n").expect("u1");
    let u2 = doc.apply_local_replace(5, 27, 27, "Edit 2\n").expect("u2");
    wal.append(WalFrame {
        client_seq: 1,
        mutation_id: "mut_1".into(),
        update_bytes: TextCrdt::encode_update_bytes(&u1),
    })
    .expect("append 1");
    wal.append(WalFrame {
        client_seq: 2,
        mutation_id: "mut_2".into(),
        update_bytes: TextCrdt::encode_update_bytes(&u2),
    })
    .expect("append 2");

    // Simulate a power-loss crash leaving a half-written corrupted frame at the tail.
    {
        let mut f = OpenOptions::new()
            .append(true)
            .open(&wal_path)
            .expect("open");
        f.write_all(&[0x40, 0x00, 0x00, 0x00, 0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02])
            .expect("write partial tail");
        f.sync_all().expect("sync");
    }

    // Reopening recovers frames 1 and 2 cleanly and flags `truncated_corrupt_tail`.
    let mut recovered = CollabWal::open(&wal_path).expect("recover wal");
    assert!(recovered.truncated_corrupt_tail());
    assert_eq!(recovered.pending_count(), 2);
    assert_eq!(recovered.header().base_text, base_text);

    // Replay recovered frames onto base_text -> exact converged text.
    let mut replayed = TextCrdt::seed_from_text(&recovered.header().base_text, 1).expect("replay");
    for frame in recovered.frames() {
        let upd =
            TextCrdt::decode_update_bytes(&frame.update_bytes, MAX_UPDATE_BYTES).expect("dec");
        replayed.apply_update(&upd).expect("apply");
    }
    assert_eq!(replayed.text(), doc.text());

    // Ack frame 1 -> only frame 2 remains; ack frame 2 -> WAL file cleanly deleted.
    recovered.ack_up_to(1).expect("ack 1");
    assert_eq!(recovered.pending_count(), 1);
    assert_eq!(recovered.frames()[0].client_seq, 2);
    recovered.ack_up_to(2).expect("ack 2");
    assert_eq!(recovered.pending_count(), 0);
    assert!(!wal_path.exists());

    // Verify bounded in-place WAL compaction preserves `base_text` and all edits.
    let compact_path = wal_dir.join("compact.wal");
    let mut doc2 = TextCrdt::seed_from_text(base_text, 1).expect("doc2");
    let mut bounded = CollabWal::create_with_limit(&compact_path, header, 700).expect("bounded");
    for i in 1u64..=12 {
        let end = doc2.len_bytes();
        let u = doc2
            .apply_local_replace(9, end, end, &format!("chunk-{i} "))
            .expect("chunk");
        bounded
            .append(WalFrame {
                client_seq: i,
                mutation_id: format!("m{i}"),
                update_bytes: TextCrdt::encode_update_bytes(&u),
            })
            .expect("append with compaction");
    }
    assert!(bounded.current_bytes() <= 700);
    assert_eq!(bounded.header().base_text, base_text);
    // Replaying the compacted WAL yields the exact final document.
    let mut replayed2 = TextCrdt::seed_from_text(base_text, 1).expect("r2");
    for frame in bounded.frames() {
        let upd =
            TextCrdt::decode_update_bytes(&frame.update_bytes, MAX_UPDATE_BYTES).expect("dec");
        replayed2.apply_update(&upd).expect("apply");
    }
    assert_eq!(replayed2.text(), doc2.text());
}

#[test]
fn bounded_decoder_rejects_malformed_oversized_and_nul_inputs_without_panicking() {
    // 1. NUL byte rejection in seeding, local replace, external ingest, and patch.
    assert_eq!(
        TextCrdt::seed_from_text("bad\0text", 1).unwrap_err(),
        CrdtError::NulByteRejected
    );
    let mut doc = TextCrdt::seed_from_text("hello", 1).expect("seed");
    assert_eq!(
        doc.apply_local_replace(1, 0, 0, "\0").unwrap_err(),
        CrdtError::NulByteRejected
    );
    assert_eq!(
        doc.ingest_external_text("hello", "he\0llo").unwrap_err(),
        CrdtError::NulByteRejected
    );

    // 2. Non-char-boundary and out-of-bounds rejection.
    let mut uni = TextCrdt::seed_from_text("🚀abc", 1).expect("uni");
    assert!(matches!(
        uni.apply_local_replace(1, 1, 2, "x"),
        Err(CrdtError::InvalidCharBoundary { offset: 1 })
    ));
    assert!(matches!(
        uni.apply_local_replace(1, 0, 99, "x"),
        Err(CrdtError::OutOfBounds { .. })
    ));

    // 3. Oversized frame rejection.
    let valid_upd = doc.apply_local_replace(1, 5, 5, " world").expect("upd");
    let encoded = TextCrdt::encode_update_bytes(&valid_upd);
    assert!(matches!(
        TextCrdt::decode_update_bytes(&encoded, 16),
        Err(CrdtError::UpdateTooLarge { .. })
    ));

    // 4. Bit-flip CRC32 rejection.
    let mut corrupted = encoded.clone();
    let last = corrupted.len() - 1;
    corrupted[last] ^= 0xFF;
    assert_eq!(
        TextCrdt::decode_update_bytes(&corrupted, MAX_UPDATE_BYTES).unwrap_err(),
        CrdtError::ChecksumMismatch
    );

    // 5. Crafted huge op-count header in tiny payload must reject cleanly without OOM/panic.
    let mut crafted_payload = Vec::new();
    crafted_payload.extend_from_slice(&1u64.to_le_bytes()); // compaction_epoch
    crafted_payload.extend_from_slice(&u32::MAX.to_le_bytes()); // absurd insert_count
    let mut crafted_frame = Vec::new();
    crafted_frame.extend_from_slice(COLLAB_WIRE_MAGIC);
    crafted_frame.push(1); // text update kind
    crafted_frame.push(1); // version 1
    crafted_frame.extend_from_slice(&(crafted_payload.len() as u32).to_le_bytes());
    crafted_frame.extend_from_slice(&super::crc32_ieee(&crafted_payload).to_le_bytes());
    crafted_frame.extend_from_slice(&crafted_payload);
    assert!(matches!(
        TextCrdt::decode_update_bytes(&crafted_frame, MAX_UPDATE_BYTES),
        Err(CrdtError::TooManyOps { .. })
    ));

    // 6. Randomized garbage bytes fuzzing against all decoders — zero panics allowed!
    let mut rng = fastrand::Rng::with_seed(0xBAD_F00D);
    for len in 0..128 {
        let garbage: Vec<u8> = (0..len).map(|_| rng.u8(..)).collect();
        let _ = TextCrdt::decode_update_bytes(&garbage, MAX_UPDATE_BYTES);
        let _ = TextCrdt::decode_state_vector(&garbage);
        let _ = ExcalidrawCrdt::decode_update_bytes(&garbage, MAX_UPDATE_BYTES);
        let _ = ExcalidrawCrdt::decode_state_vector(&garbage);
        let _ = super::wal::decode_wal_bytes(&garbage);
    }

    // 7. Empty TextUpdate is a harmless no-op.
    let empty = TextUpdate::default();
    let res = doc.apply_update(&empty).expect("empty apply");
    assert!(!res.changed);
    assert_eq!(res.applied_ops, 0);
}
