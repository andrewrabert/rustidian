//! Reusable [`ServerClient`] + [`VaultBackend`] conformance test suite.
//!
//! Designed so Phase 1 (`LocalClient`) and Phase 3 (`RemoteClient` over loopback
//! HTTPS/HTTP and Unix domain sockets) execute the exact same end-to-end assertions
//! against a disposable copy of `demo-vault/`.

use crate::{
    error::ClientError,
    traits::{
        AssetState, BookmarkUpdateRequest, CancellationToken, NoteListFilter, PagedNoteChunk,
        ResolvedAssetTarget, ServerClient, SyncUpdate,
    },
};
use chrono::NaiveDate;
use rustidian_protocol::{
    AppearanceMode, BookmarkItemDto, ByteRangeEdit, ConflictResolution, CreateDrawingRequest,
    CreateNoteRequest, DailyConfigDto, DrawingLibraryDto, ExplorerOrderDto, FrecencyOpenItem,
    FrecencyRecordRequest, GraphOptionsDto, HomeNoteTargetDto, ImportAttachmentRequest,
    ImportHtmlRequest, LocalGraphRequestDto, NoteAidsConfigDto, NotePatchRequest,
    PeriodicConfigDto, PeriodicGranularity, PeriodicNoteConfigDto, ProfilePreferencesPatch,
    RecoveryConfigDto, RecoveryRestoreRequest, ResolveConflictRequest, Revision, SaveNoteRequest,
    SavedTabDto, TabViewMode, TableLayoutsDto, TemplatesConfigDto, UniqueConfigDto, UniqueNoteMode,
    UniqueNoteRequest, VaultId, VaultPath, VaultSettingsPatch, WorkspaceLayoutDto,
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

/// Recursively copies `demo-vault/` (or any template vault) into a disposable temp directory.
pub fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Returns the workspace `demo-vault/` path relative to `rustidian-client`.
#[must_use]
pub fn demo_vault_source_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../demo-vault")
}

/// Runs the complete backend-blind conformance suite against any [`ServerClient`] + [`VaultId`]
/// backed by a disposable copy of `demo-vault/`.
pub async fn run_full_vault_conformance(
    client: &dyn ServerClient,
    vault_id: &VaultId,
    expect_local_embedded: bool,
) -> Result<(), ClientError> {
    // 1. Health, capabilities, and vault discovery
    let health = client.health().await?;
    assert_eq!(health.status, rustidian_protocol::HealthStatus::Ok);

    let caps = client.capabilities().await?;
    assert_eq!(caps.api_version, "v1");
    if expect_local_embedded {
        assert!(!caps.features.realtime_collab);
        assert!(client.account().is_none());
        assert!(client.admin().is_none());
    }

    let vaults = client.list_vaults().await?;
    assert!(vaults.iter().any(|v| &v.id == vault_id));

    let backend = client.open_vault(vault_id).await?;
    if expect_local_embedded {
        assert!(backend.collab().is_none());
        assert!(!backend.identity().capabilities.realtime_collab);
        assert!(!backend.identity().capabilities.advisory_locks);
    }

    // 2. Two-phase start_sync snapshot + backlinks + link resolution + timestamps
    let sync = backend.start_sync(CancellationToken::new()).await?;
    let mut saw_phase1 = false;
    let mut final_snapshot = None;
    while let Some(update) = sync.recv().await {
        match update? {
            SyncUpdate::Phase1(snap) => {
                assert!(!snap.content_indexed());
                assert!(snap.contains_note(&VaultPath::new("Home.md")?));
                saw_phase1 = true;
            }
            SyncUpdate::Progress { .. } => {}
            SyncUpdate::Complete(snap) => {
                assert!(snap.content_indexed());
                final_snapshot = Some(snap);
            }
        }
    }
    assert!(saw_phase1, "start_sync must emit Phase1 snapshot");
    let snapshot = final_snapshot.expect("start_sync must emit Complete snapshot");

    let home = VaultPath::new("Home.md")?;
    let first_steps = VaultPath::new("Notes/First steps.md")?;
    let dawn = VaultPath::new("Images/Dawn.png")?;
    assert!(snapshot.timestamps(&home).is_some());
    assert!(snapshot.timestamps(&dawn).is_some());
    assert_eq!(
        snapshot.resolve_link(&home, "Notes/First steps"),
        Some(first_steps.clone())
    );
    if expect_local_embedded {
        assert!(!snapshot.backlinks(&first_steps).is_empty());
    }

    // 3. Vault status, tree, note listing, outline, blocks, links, backlinks, properties
    let status = backend.vault_status().await?;
    assert!(status.content_indexed);
    let tree = backend.vault_tree().await?;
    assert!(!tree.notes.is_empty());
    let listed = backend.list_notes(NoteListFilter::default()).await?;
    assert!(!listed.items.is_empty());

    let outline = backend.note_outline(&home).await?;
    assert!(!outline.headings.is_empty());
    let blocks = backend.note_blocks(&home, None).await?;
    assert!(!blocks.blocks.is_empty());
    let links = backend.note_links(&home).await?;
    assert!(!links.links.is_empty());
    let backlinks = backend.note_backlinks(&first_steps).await?;
    assert!(!backlinks.backlinks.is_empty());

    // 4. Note CRUD, byte-exact Markdown preservation (CRLF, no trailing newline, frontmatter),
    //    CAS If-Match success & 412 revision_mismatch rejection, patch_note, conflict copy/overwrite
    let exact_path = VaultPath::new("Conformance/ByteExact.md")?;
    let exact_bytes =
        "---\r\ntitle: Exact\r\ntags:\r\n  - test\r\n---\r\nLine 1\r\nLine 2 without newline";
    let created = backend
        .create_note(CreateNoteRequest {
            path: Some(exact_path.clone()),
            folder: None,
            content: exact_bytes.to_owned(),
            on_conflict: ConflictResolution::Fail,
        })
        .await?;
    assert_eq!(created.content, exact_bytes);
    let rev1 = created.revision.clone();

    // Creating again at same path without expected_revision must fail with 412 revision_mismatch.
    let dup_err = backend
        .save_note(SaveNoteRequest {
            path: Some(exact_path.clone()),
            content: "overwrite attempt".into(),
            expected_revision: None,
            on_conflict: ConflictResolution::Fail,
            mutation_id: None,
            lock_id: None,
        })
        .await
        .expect_err("duplicate create must fail with revision_mismatch");
    assert!(dup_err.is_revision_mismatch());

    // CAS save with matching If-Match succeeds.
    let updated_text =
        "---\r\ntitle: Exact\r\ntags:\r\n  - test\r\n---\r\nLine 1\r\nLine 2 updated";
    let saved = backend
        .save_note(SaveNoteRequest {
            path: Some(exact_path.clone()),
            content: updated_text.to_owned(),
            expected_revision: Some(rev1.clone()),
            on_conflict: ConflictResolution::Fail,
            mutation_id: None,
            lock_id: None,
        })
        .await?;
    assert_ne!(saved.revision, rev1);
    assert_eq!(backend.read_note(&exact_path).await?.content, updated_text);

    // CAS save with stale rev1 fails with 412 revision_mismatch.
    let stale_err = backend
        .save_note(SaveNoteRequest {
            path: Some(exact_path.clone()),
            content: "stale write".into(),
            expected_revision: Some(rev1.clone()),
            on_conflict: ConflictResolution::Fail,
            mutation_id: None,
            lock_id: None,
        })
        .await
        .expect_err("stale CAS save must fail with revision_mismatch");
    assert!(stale_err.is_revision_mismatch());
    assert_eq!(
        stale_err.problem().and_then(|p| p.current_revision.clone()),
        Some(saved.revision.clone())
    );

    // Surgical patch_note edit
    let needle = "Line 2 updated";
    let start_byte = updated_text.find(needle).expect("needle present");
    let end_byte = start_byte + needle.len();
    let patched = backend
        .patch_note(NotePatchRequest {
            path: Some(exact_path.clone()),
            base_revision: saved.revision.clone(),
            edits: Some(vec![ByteRangeEdit {
                start_byte,
                end_byte,
                replacement: "Line 2 patched".into(),
            }]),
            three_way_text: None,
            mutation_id: None,
            origin_hint: None,
            lock_id: None,
            strict: true,
        })
        .await?;
    assert_eq!(patched.applied_edits, 1);
    assert!(
        backend
            .read_note(&exact_path)
            .await?
            .content
            .ends_with("Line 2 patched")
    );

    // Frontmatter property patch & delete
    let props = backend.note_properties(&exact_path).await?;
    assert!(props.has_frontmatter);
    assert_eq!(
        props.properties.get("title"),
        Some(&serde_json::json!("Exact"))
    );
    let patched_props = backend
        .patch_note_property(&exact_path, "status", serde_json::json!("verified"), None)
        .await?;
    assert_eq!(
        patched_props.properties.get("status"),
        Some(&serde_json::json!("verified"))
    );
    let deleted_props = backend
        .delete_note_property(&exact_path, "status", None)
        .await?;
    assert!(!deleted_props.properties.contains_key("status"));

    // Conflict resolution: Copy & Overwrite
    let copy_doc = backend
        .resolve_conflict(ResolveConflictRequest {
            path: exact_path.clone(),
            content: "Conflict copy body".into(),
            resolution: ConflictResolution::Copy,
            mutation_id: None,
        })
        .await?;
    assert!(copy_doc.path.as_str().contains("conflict copy"));
    assert_eq!(copy_doc.content, "Conflict copy body");

    let overwrite_doc = backend
        .resolve_conflict(ResolveConflictRequest {
            path: exact_path.clone(),
            content: "Explicit overwrite body".into(),
            resolution: ConflictResolution::Overwrite,
            mutation_id: None,
        })
        .await?;
    assert_eq!(overwrite_doc.path, exact_path);
    assert_eq!(overwrite_doc.content, "Explicit overwrite body");

    // Paged read (large note > 256 KiB)
    let large_path = VaultPath::new("Conformance/Large.md")?;
    let large_body = "abcdefghij\n".repeat(30_000);
    backend
        .create_note(CreateNoteRequest {
            path: Some(large_path.clone()),
            folder: None,
            content: large_body.clone(),
            on_conflict: ConflictResolution::Fail,
        })
        .await?;
    let paged_stream = backend
        .read_note_paged(&large_path, CancellationToken::new())
        .await?;
    let mut saw_preview = false;
    let mut saw_complete = false;
    while let Some(chunk) = paged_stream.recv().await {
        match chunk? {
            PagedNoteChunk::Preview { text, total_bytes } => {
                assert!(!text.is_empty());
                assert_eq!(total_bytes, large_body.len() as u64);
                saw_preview = true;
            }
            PagedNoteChunk::Complete(doc) => {
                assert_eq!(doc.content.len(), large_body.len());
                saw_complete = true;
            }
        }
    }
    assert!(saw_preview && saw_complete);

    // 5. Folder create, duplicate, copy, guarded rename with link rewriting, move, trash + restore
    let folder = backend
        .create_folder(&VaultPath::new("Conformance/Sub")?)
        .await?;
    assert_eq!(folder.as_str(), "Conformance/Sub");

    let target_note = VaultPath::new("Conformance/Target.md")?;
    let referrer_note = VaultPath::new("Conformance/Referrer.md")?;
    backend
        .create_note(CreateNoteRequest {
            path: Some(target_note.clone()),
            folder: None,
            content: "# Target\n".into(),
            on_conflict: ConflictResolution::Fail,
        })
        .await?;
    backend
        .create_note(CreateNoteRequest {
            path: Some(referrer_note.clone()),
            folder: None,
            content: "Links to [[Conformance/Target]].\n".into(),
            on_conflict: ConflictResolution::Fail,
        })
        .await?;

    let dup_note = backend.duplicate_note(&target_note).await?;
    assert_ne!(dup_note, target_note);
    let copied = backend
        .copy_entry(&target_note, &folder, CancellationToken::new())
        .await?;
    assert!(copied.to.as_str().starts_with("Conformance/Sub/"));

    // Guarded rename with link rewrite
    let renamed_target = VaultPath::new("Conformance/RenamedTarget.md")?;
    let planned = backend.plan_rename(&target_note, &renamed_target).await?;
    assert_eq!(planned.plan.to, renamed_target);
    let exec = backend.execute_rename(&planned.plan_token, true).await?;
    assert_eq!(exec.path, renamed_target);
    assert!(exec.updated_notes >= 1);
    let updated_ref = backend.read_note(&referrer_note).await?;
    assert!(updated_ref.content.contains("RenamedTarget"));

    // Move entry
    let moved = backend
        .move_entries(std::slice::from_ref(&dup_note), &folder, false, true)
        .await?;
    assert_eq!(moved.moved.len(), 1);
    let moved_dest = moved.moved[0].to.clone();

    // Trash + list_trash + restore_trash
    let receipt = backend
        .trash_entries(std::slice::from_ref(&moved_dest))
        .await?;
    assert_eq!(receipt.entries.len(), 1);
    assert!(backend.read_note(&moved_dest).await.is_err());
    let trashed = backend.list_trash().await?;
    assert!(trashed.iter().any(|e| e.original_path == moved_dest));

    let restored = backend.restore_trash(&receipt, false).await?;
    assert_eq!(restored.restored_paths.len(), 1);
    assert_eq!(backend.read_note(&moved_dest).await?.content, "# Target\n");

    // HTML import + Drawing creation
    let imported = backend
        .import_html(ImportHtmlRequest {
            html: "<h1>Hello</h1><p>World &amp; Friends</p>".into(),
            folder: Some(folder.clone()),
            title: Some("Imported Page".into()),
            source_url: None,
        })
        .await?;
    assert!(imported.content.contains("Hello"));

    let drawing = backend
        .create_drawing(CreateDrawingRequest {
            folder: Some(folder.clone()),
            title: Some("Arch Diagram".into()),
            now: None,
        })
        .await?;
    assert!(drawing.path.as_str().ends_with(".excalidraw.md"));

    // 6. Search, Query, Dataview, Resolve Link, Graph global/local/facets
    let file_hits = backend.search_files("First steps", 5).await?;
    assert!(!file_hits.is_empty());

    let query_res = backend.run_query("First", Some(20), None).await?;
    assert!(query_res.total_matches >= 1);

    let dv = backend
        .evaluate_dataview(
            "TABLE title FROM \"Conformance\"",
            NaiveDate::from_ymd_opt(2026, 4, 15).unwrap(),
        )
        .await?;
    assert_eq!(dv.status, rustidian_protocol::DataviewStatus::Table);

    let link_res = backend
        .resolve_link(Some(&home), "Notes/First steps")
        .await?;
    assert!(link_res.resolved);
    assert_eq!(link_res.path, Some(first_steps.clone()));

    let g_global = backend.graph_global(&GraphOptionsDto::default()).await?;
    assert!(!g_global.nodes.is_empty());
    let g_local = backend
        .graph_local(&LocalGraphRequestDto {
            options: GraphOptionsDto::default(),
            root: home.clone(),
            depth: 1,
            incoming: true,
            outgoing: true,
            neighbor_links: false,
        })
        .await?;
    assert!(!g_local.nodes.is_empty());
    let _facets = backend.graph_facets().await?;

    // 7. Note Aids: Templates, Daily, Periodic, Unique, Random
    backend.create_folder(&VaultPath::new("Templates")?).await?;
    let tpl_path = VaultPath::new("Templates/Meeting.md")?;
    backend
        .create_note(CreateNoteRequest {
            path: Some(tpl_path.clone()),
            folder: None,
            content: "# {{title}} ({{date}})\n".into(),
            on_conflict: ConflictResolution::Fail,
        })
        .await?;

    backend
        .update_vault_settings(VaultSettingsPatch {
            always_update_links: Some(true),
            note_aids: Some(NoteAidsConfigDto {
                templates: TemplatesConfigDto {
                    folder: "Templates".into(),
                    date_format: "YYYY-MM-DD".into(),
                    time_format: "HH:mm".into(),
                },
                daily: DailyConfigDto {
                    folder: "Daily".into(),
                    format: "YYYY-MM-DD".into(),
                    template: "Templates/Meeting.md".into(),
                },
                unique: UniqueConfigDto {
                    folder: "Conformance".into(),
                    format: "YYYYMMDDHHmm".into(),
                    template: String::new(),
                },
                periodic: PeriodicConfigDto {
                    weekly: PeriodicNoteConfigDto {
                        enabled: true,
                        format: "gggg-[W]ww".into(),
                        folder: "Weekly".into(),
                        template: String::new(),
                    },
                    ..PeriodicConfigDto::default()
                },
            }),
            recovery_config: None,
            attachment_folder: None,
            collab: None,
        })
        .await?;

    let templates = backend.list_templates().await?;
    assert!(templates.iter().any(|t| t.path == tpl_path));
    let expanded = backend.expand_template(&tpl_path, "Sync Standup").await?;
    assert!(expanded.starts_with("# Sync Standup ("));

    let day = NaiveDate::from_ymd_opt(2026, 4, 15).unwrap();
    let daily = backend.open_or_create_daily(day).await?;
    assert!(daily.created);
    assert!(daily.note.path.as_str().contains("2026-04-15"));
    let daily_again = backend.open_or_create_daily(day).await?;
    assert!(!daily_again.created);

    let weekly = backend
        .open_or_create_periodic(PeriodicGranularity::Weekly, day)
        .await?;
    assert!(weekly.created);

    let unique = backend
        .create_unique_note(UniqueNoteRequest {
            mode: UniqueNoteMode::Create,
            title: None,
            now: None,
        })
        .await?;
    assert!(unique.note.is_some());

    let random = backend.pick_random_note(Some(&home)).await?;
    assert!(random.is_some());

    // 8. File Recovery (capture, list, read, diff, restore, configure, clear)
    let hist = backend.history();
    let cfg = hist
        .configure(RecoveryConfigDto {
            interval_minutes: 5.0,
            keep_days: 14.0,
        })
        .await?;
    assert_eq!(cfg.keep_days, 14.0);

    let captured = hist
        .capture_snapshot(&exact_path, "Snapshot V1\nLine B\n", true)
        .await?;
    assert!(captured);
    let rec_files = hist.list_files().await?;
    assert!(rec_files.iter().any(|f| f.path == exact_path));
    let versions = hist.list_versions(&exact_path).await?;
    assert!(!versions.is_empty());
    let vid = versions[0].id;
    let ver_content = hist.read_version(&exact_path, vid).await?;
    assert_eq!(ver_content.content, "Snapshot V1\nLine B\n");
    let diff = hist.diff_version(&exact_path, vid, None).await?;
    assert!(!diff.lines.is_empty());
    let restored_note = hist
        .restore_version(RecoveryRestoreRequest {
            path: exact_path.clone(),
            version_id: vid,
            on_conflict: ConflictResolution::Overwrite,
        })
        .await?;
    assert_eq!(restored_note.content, "Snapshot V1\nLine B\n");
    hist.clear().await?;
    assert!(hist.list_files().await?.is_empty());

    // 9. Vault Config, Settings, Bookmarks, Explorer Order, Workspaces, Table Layouts
    let vcfg = backend.vault_config().await?;
    assert_eq!(&vcfg.vault_id, vault_id);
    let vset = backend.vault_settings().await?;
    assert!(vset.always_update_links);

    let bms = backend
        .add_bookmark(BookmarkItemDto {
            path: home.clone(),
            title: Some("Start".into()),
        })
        .await?;
    assert_eq!(bms.items.len(), 1);
    let bms = backend
        .update_bookmark(
            0,
            BookmarkUpdateRequest {
                title: Some("Home Page".into()),
                new_index: None,
            },
        )
        .await?;
    assert_eq!(bms.items[0].title.as_deref(), Some("Home Page"));
    let bms = backend.delete_bookmark(0).await?;
    assert!(bms.items.is_empty());
    let bms = backend
        .put_bookmarks(
            vec![BookmarkItemDto {
                path: first_steps.clone(),
                title: None,
            }],
            Some(&bms.revision),
        )
        .await?;
    assert_eq!(bms.items.len(), 1);

    let order = backend.get_explorer_order().await?;
    let mut new_map = BTreeMap::new();
    new_map.insert(String::new(), vec!["Home.md".into(), "Notes".into()]);
    let saved_order = backend
        .put_explorer_order(
            ExplorerOrderDto {
                revision: order.revision.clone(),
                order: new_map.clone(),
            },
            Some(&order.revision),
        )
        .await?;
    assert_eq!(saved_order.order, new_map);

    let layout = WorkspaceLayoutDto {
        tabs: vec![SavedTabDto {
            path: home.clone(),
            view: TabViewMode::LivePreview,
            editing_view: TabViewMode::LivePreview,
            pinned: true,
        }],
        active: 0,
        left: true,
        right: false,
        left_width: 240.0,
        right_width: 280.0,
        right_tab: 0,
    };
    let saved_ws = backend.save_workspace("Writing", layout).await?;
    assert_eq!(saved_ws.name, "Writing");
    let got_ws = backend.get_workspace("Writing").await?;
    assert_eq!(got_ws.name, "Writing");
    let _act = backend.activate_workspace("Writing").await?;
    let ws_list = backend.list_workspaces().await?;
    assert_eq!(ws_list.active_name.as_deref(), Some("Writing"));
    backend.delete_workspace("Writing").await?;

    let tl = backend.get_table_layouts().await?;
    let mut tl_map = BTreeMap::new();
    tl_map.insert("Home.md#0".into(), serde_json::json!([120, 240]));
    let saved_tl = backend
        .put_table_layouts(
            TableLayoutsDto {
                revision: tl.revision.clone(),
                layouts: tl_map.clone(),
            },
            Some(&tl.revision),
        )
        .await?;
    assert_eq!(saved_tl.layouts, tl_map);

    // 10. Attachments & AssetProvider poll/resolution
    let att_bytes = b"\x89PNG\r\n\x1a\nfakepng".to_vec();
    let att_summary = backend
        .import_attachment(ImportAttachmentRequest {
            path: Some(VaultPath::new("Images/test-upload.png")?),
            folder: None,
            file_name: None,
            content_type: Some("image/png".into()),
            bytes: att_bytes.clone(),
            source_note: None,
        })
        .await?;
    let read_att = backend.read_attachment(&att_summary.path).await?;
    assert_eq!(read_att.bytes, att_bytes);
    let _put_att = backend
        .put_attachment(
            &att_summary.path,
            b"\x89PNG\r\n\x1a\nupdated".to_vec(),
            Some("image/png"),
            Some(&att_summary.revision),
            None,
        )
        .await?;
    assert!(!backend.list_attachments().await?.is_empty());

    let assets = client.assets();
    assert_eq!(
        assets.resolve_target(&snapshot, &home, "Images/Dawn.png"),
        ResolvedAssetTarget::VaultAsset(dawn.clone())
    );
    let mut ready_blob = None;
    for _ in 0..100 {
        match assets.poll_asset(vault_id, &dawn) {
            AssetState::Ready(blob) => {
                ready_blob = Some(blob);
                break;
            }
            AssetState::Loading if !expect_local_embedded => {
                #[cfg(feature = "remote")]
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                #[cfg(not(feature = "remote"))]
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            other => panic!("expected AssetState::Ready for asset, got {other:?}"),
        }
    }
    let blob = ready_blob.expect("asset fetch timed out waiting for AssetState::Ready");
    assert!(blob.uri.starts_with("bytes://rustidian/"));
    assert!(!blob.bytes.is_empty());

    // 11. ProfileClient (preferences, theme-css, hotkeys, home-note, frecency, drawing-library)
    let profile = client.profile();
    let patched_prefs = profile
        .patch_preferences(ProfilePreferencesPatch {
            palette: Some("Kanagawa".into()),
            appearance: Some(AppearanceMode::Dark),
            button_outlines: Some(true),
            ..ProfilePreferencesPatch::default()
        })
        .await?;
    assert_eq!(
        patched_prefs.preferences.palette.as_deref(),
        Some("Kanagawa")
    );
    assert_eq!(
        profile.get_preferences().await?.preferences.appearance,
        Some(AppearanceMode::Dark)
    );

    let css = profile
        .put_theme_css(":root { --accent: #00aa88; }".into())
        .await?;
    assert_eq!(profile.get_theme_css().await?.css, css.css);

    let mut bindings = BTreeMap::new();
    bindings.insert("Quick open".into(), vec!["Ctrl+P".into()]);
    let hk = profile.put_hotkeys(bindings.clone()).await?;
    assert_eq!(hk.bindings, bindings);
    assert_eq!(profile.get_hotkeys().await?.bindings, bindings);

    let hn = profile
        .put_home_note(Some(HomeNoteTargetDto {
            vault_id: Some(vault_id.clone()),
            path: Some(home.clone()),
        }))
        .await?;
    assert_eq!(
        hn.target.as_ref().and_then(|t| t.path.as_ref()),
        Some(&home)
    );

    profile
        .record_open(FrecencyRecordRequest {
            opens: vec![FrecencyOpenItem {
                vault_id: vault_id.clone(),
                path: home.clone(),
                opened_at_epoch: None,
            }],
        })
        .await?;
    let frec = profile.get_frecency(Some(10)).await?;
    assert!(frec.entries.iter().any(|e| e.path == home && e.count >= 1));

    let lib = profile
        .put_drawing_library(DrawingLibraryDto {
            revision: Revision::new("init"),
            library_type: "excalidrawlib".into(),
            version: 2,
            library_items: vec![serde_json::json!({"id": "item_1"})],
        })
        .await?;
    assert_eq!(lib.library_items.len(), 1);
    assert_eq!(profile.get_drawing_library().await?.library_items.len(), 1);

    Ok(())
}
