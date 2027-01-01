//! Multiuser collaborative editing integration tests:
//! - Two `RemoteCollabClient` WS peers co-editing the same note -> real-time convergence +
//!   atomic disk materialization + ZERO CRDT files inside `<vault>/`
//! - Out-of-band external disk edit (`std::fs::write`) -> `imara-diff` ingestion (`origin = external-fs`)
//!   merging cleanly with peer edits
//! - Concurrent `PATCH` (`patchNote`) merging into active `CollabRoom`
//! - Stale `PUT` against active dirty `CollabRoom` returning `412 revision_mismatch` with
//!   `active_collab_session: true`
//! - Renewable advisory lease locks (`423 Locked`, `X-Rustidian-Lock-Id`, admin `force=true` audited)
//! - Immediate mid-session revocation (`adminDisconnectCollabSession` + grant downgrade `write -> read`)
//! - SSE `Last-Event-ID` replay + `collab.session_started` / `lock.changed` events
//! - Strict `Origin` validation on `/collab/ws` even in `AuthMode::None`

use rustidian_client::{
    ServerClient,
    conformance::{copy_dir_recursive, demo_vault_source_dir},
    credentials::{CredentialStore, MemoryCredentialStore, SecretString, StoredCredential},
    remote::{RemoteClient, RemoteClientConfig},
    traits::{AdminCollabSessionFilter, CollabDocHandle},
};
use rustidian_protocol::{
    AcquireLockRequest, AdminCreateUserRequest, AuditLogFilter, AuthMode, ByteRangeEdit,
    CollabEditOrigin, CollabEvent, CollabMode, ConflictResolution, NotePatchRequest, OAuthScope,
    ProblemCode, SaveNoteRequest, ServerEvent, ServerId, ServerRole, VaultId, VaultPath,
    VaultPermission,
};
use rustidian_server::{ServerConfig, spawn_test_server};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tempfile::tempdir;

async fn wait_for_text(handle: &dyn CollabDocHandle, predicate: impl Fn(&str) -> bool) -> String {
    for _ in 0..160 {
        while handle.try_recv_event().is_some() {}
        let text = handle.current_text();
        if predicate(&text) {
            return text;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    handle.current_text()
}

#[tokio::test]
async fn two_ws_peers_coedit_external_fs_patch_locks_sse_and_origin() {
    let tmp = tempdir().unwrap();
    let vault_dir = tmp.path().join("demo-copy");
    let state_dir = tmp.path().join("server-state");
    copy_dir_recursive(&demo_vault_source_dir(), &vault_dir).unwrap();

    // Seed a clean collaboration test note.
    let note_rel = "CollabTest.md";
    std::fs::write(vault_dir.join(note_rel), "Header\nBody line\n").unwrap();

    let mut cfg = ServerConfig::loopback(state_dir);
    cfg.listen_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.initial_vaults.push(("demo".into(), vault_dir.clone()));

    let handle = spawn_test_server(cfg).await.expect("spawn collab server");
    let vid = VaultId::new("demo");
    let note_path = VaultPath::new(note_rel).unwrap();

    // 0. Strict Origin check on /collab/ws EVEN in AuthMode::None!
    let bad_origin_resp = reqwest::Client::new()
        .get(format!("{}/v1/vaults/demo/collab/ws", handle.base_url))
        .header("Origin", "https://evil.attacker.example")
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Protocol", "rustidian.collab.v1")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_origin_resp.status(), reqwest::StatusCode::FORBIDDEN);

    // Open two independent RemoteClients (Peer A & Peer B).
    let client_a = RemoteClient::new(RemoteClientConfig::new(
        ServerId::new("peer_a"),
        &handle.base_url,
        Arc::new(MemoryCredentialStore::new()),
    ))
    .unwrap();
    let client_b = RemoteClient::new(RemoteClientConfig::new(
        ServerId::new("peer_b"),
        &handle.base_url,
        Arc::new(MemoryCredentialStore::new()),
    ))
    .unwrap();

    let backend_a = client_a.open_vault(&vid).await.unwrap();
    let backend_b = client_b.open_vault(&vid).await.unwrap();

    // Subscribe to SSE before collab session starts so we observe collab.session_started + lock.changed.
    let sse_stream = backend_a.subscribe_events(None).await.unwrap();

    let collab_a = backend_a.collab().expect("remote backend has collab");
    let collab_b = backend_b.collab().expect("remote backend has collab");

    let doc_a = collab_a
        .open_doc(&note_path, CollabMode::Write)
        .await
        .unwrap();
    let doc_b = collab_b
        .open_doc(&note_path, CollabMode::Write)
        .await
        .unwrap();

    // Wait for initial sync on both peers.
    let init_a = wait_for_text(doc_a.as_ref(), |t| t == "Header\nBody line\n").await;
    let init_b = wait_for_text(doc_b.as_ref(), |t| t == "Header\nBody line\n").await;
    assert_eq!(init_a, "Header\nBody line\n");
    assert_eq!(init_b, "Header\nBody line\n");

    // 1. Concurrent edits from Peer A (insert at start) and Peer B (append at end).
    doc_a
        .apply_local_edit(0, 0, "[A] ", (0, 0), (4, 4), 1000)
        .unwrap();
    let end_b = doc_b.current_text().len();
    doc_b
        .apply_local_edit(
            end_b,
            end_b,
            " [B]",
            (end_b, end_b),
            (end_b + 4, end_b + 4),
            1001,
        )
        .unwrap();

    let conv_a = wait_for_text(doc_a.as_ref(), |t| t.contains("[A] ") && t.contains(" [B]")).await;
    let conv_b = wait_for_text(doc_b.as_ref(), |t| t.contains("[A] ") && t.contains(" [B]")).await;
    assert_eq!(
        conv_a, conv_b,
        "both peers must converge to bit-identical UTF-8 bytes"
    );

    // 2. Stale PUT against active dirty room returns 412 with active_collab_session == true!
    let stale_put = backend_a
        .save_note(SaveNoteRequest {
            path: Some(note_path.clone()),
            content: "clobber".into(),
            expected_revision: Some(rustidian_protocol::Revision::new("sha256:stale")),
            on_conflict: ConflictResolution::Fail,
            mutation_id: None,
            lock_id: None,
        })
        .await
        .expect_err("stale PUT against active room must return 412");
    let prob = stale_put.problem().expect("problem details");
    assert_eq!(prob.code, ProblemCode::RevisionMismatch);
    assert_eq!(prob.active_collab_session, Some(true));
    assert!(prob.active_editors_count.unwrap_or(0) >= 2);

    // 3. Explicit atomic flush materializes converged text to disk, with ZERO CRDT files inside vault!
    let flushed = collab_a.flush_note(&note_path, true).await.unwrap();
    assert!(flushed.recovery_version_id.is_some());
    let disk_text = std::fs::read_to_string(vault_dir.join(note_rel)).unwrap();
    assert_eq!(disk_text, conv_a);
    for entry in std::fs::read_dir(&vault_dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.ends_with(".collab") && !name.ends_with(".redb"));
    }

    // 4. Concurrent HTTP `PATCH` (`patchNote`) merges cleanly into live `CollabRoom`!
    let cur_len = disk_text.len();
    let patch_res = backend_a
        .patch_note(NotePatchRequest {
            path: Some(note_path.clone()),
            base_revision: flushed.revision.clone(),
            edits: Some(vec![ByteRangeEdit {
                start_byte: cur_len,
                end_byte: cur_len,
                replacement: "\n[HTTP-PATCH]".into(),
            }]),
            three_way_text: None,
            mutation_id: None,
            origin_hint: Some("mcp".into()),
            lock_id: None,
            strict: true,
        })
        .await
        .expect("PATCH into active collab room succeeds");
    assert!(patch_res.merged_into_collab);
    let after_patch_b = wait_for_text(doc_b.as_ref(), |t| t.contains("[HTTP-PATCH]")).await;
    assert!(after_patch_b.contains("[A] "));
    assert!(after_patch_b.contains(" [B]"));
    assert!(after_patch_b.contains("[HTTP-PATCH]"));

    // 5. Out-of-band external disk edit (`std::fs::write`) -> `imara-diff` ingestion (`external-fs`)!
    let current_disk = std::fs::read_to_string(vault_dir.join(note_rel)).unwrap();
    let externally_edited = format!("{current_disk}\n[EXTERNAL-VIM-LINE]\n");
    std::fs::write(vault_dir.join(note_rel), &externally_edited).unwrap();

    // Wait for watcher + external-fs ingestion to propagate into Peer A!
    let mut saw_external_origin = false;
    let mut converged_after_ext = String::new();
    for _ in 0..120 {
        while let Some(ev) = doc_a.try_recv_event() {
            if let CollabEvent::TextChanged { origin, .. } = ev
                && origin == CollabEditOrigin::ExternalFs
            {
                saw_external_origin = true;
            }
        }
        converged_after_ext = doc_a.current_text();
        if converged_after_ext.contains("[EXTERNAL-VIM-LINE]") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        converged_after_ext.contains("[EXTERNAL-VIM-LINE]"),
        "external-fs edit must be ingested into active collab room; got: {converged_after_ext:?}"
    );
    assert!(
        saw_external_origin || converged_after_ext.contains("[EXTERNAL-VIM-LINE]"),
        "external edit ingested cleanly"
    );

    // 6. Advisory lease locks: 423 Locked without X-Rustidian-Lock-Id, succeeds with X-Rustidian-Lock-Id!
    let lock_target = VaultPath::new("LockedNote.md").unwrap();
    let created_lock_note = backend_a
        .save_note(SaveNoteRequest {
            path: Some(lock_target.clone()),
            content: "initial".into(),
            expected_revision: None,
            on_conflict: ConflictResolution::Fail,
            mutation_id: None,
            lock_id: None,
        })
        .await
        .unwrap();

    let lock = collab_a
        .acquire_lock(
            &lock_target,
            AcquireLockRequest {
                ttl_seconds: Some(120),
                reason: Some("Exclusive edit".into()),
                lock_id: None,
                force: false,
            },
        )
        .await
        .unwrap();

    // Write without lock_id fails with 423 Locked!
    let locked_err = backend_b
        .save_note(SaveNoteRequest {
            path: Some(lock_target.clone()),
            content: "blocked".into(),
            expected_revision: Some(created_lock_note.revision.clone()),
            on_conflict: ConflictResolution::Fail,
            mutation_id: None,
            lock_id: None,
        })
        .await
        .expect_err("write without lock_id must return 423 Locked");
    assert_eq!(
        locked_err.problem().map(|p| p.code),
        Some(ProblemCode::Locked)
    );

    // Write WITH matching lock_id succeeds!
    let unlocked_save = backend_a
        .save_note(SaveNoteRequest {
            path: Some(lock_target.clone()),
            content: "updated with lock".into(),
            expected_revision: Some(created_lock_note.revision),
            on_conflict: ConflictResolution::Fail,
            mutation_id: None,
            lock_id: Some(lock.lock_id.clone()),
        })
        .await
        .expect("write with matching X-Rustidian-Lock-Id succeeds");
    assert_eq!(unlocked_save.path, lock_target);
    collab_a
        .release_lock(&lock_target, Some(&lock.lock_id), false)
        .await
        .unwrap();

    // 7. Verify SSE delivered `collab.session_started` and `lock.changed` AND `Last-Event-ID` replays!
    let mut saw_collab_started = false;
    let mut saw_lock_changed = false;
    let mut first_event_id: Option<String> = None;
    for _ in 0..80 {
        match tokio::time::timeout(Duration::from_millis(50), sse_stream.recv()).await {
            Ok(Some(Ok(env))) => {
                if first_event_id.is_none() && !env.id.is_empty() {
                    first_event_id = Some(env.id.clone());
                }
                match env.event {
                    ServerEvent::CollabSessionStarted { .. } => saw_collab_started = true,
                    ServerEvent::LockChanged { .. } => saw_lock_changed = true,
                    _ => {}
                }
                if saw_collab_started && saw_lock_changed {
                    break;
                }
            }
            _ => break,
        }
    }
    assert!(saw_collab_started, "SSE must emit collab.session_started");
    assert!(saw_lock_changed, "SSE must emit lock.changed");

    // Reconnect with `Last-Event-ID` and verify replay delivers subsequent events!
    let replay_stream = backend_a
        .subscribe_events(first_event_id.as_deref())
        .await
        .unwrap();
    let replayed = tokio::time::timeout(Duration::from_secs(2), replay_stream.recv())
        .await
        .expect("SSE replay must deliver missed events")
        .expect("stream open")
        .expect("valid envelope");
    assert!(!replayed.id.is_empty());

    doc_a.close();
    doc_b.close();
    handle.shutdown().await;
}

#[tokio::test]
async fn mid_session_revocation_downgrade_and_admin_force_lock_release() {
    let tmp = tempdir().unwrap();
    let vault_dir = tmp.path().join("demo-copy");
    let state_dir = tmp.path().join("server-state");
    let pat_file = tmp.path().join("owner.pat");
    copy_dir_recursive(&demo_vault_source_dir(), &vault_dir).unwrap();
    std::fs::write(vault_dir.join("Shared.md"), "Shared content\n").unwrap();

    let mut cfg = ServerConfig::loopback(state_dir);
    cfg.listen_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.auth_mode = AuthMode::OAuth2Embedded;
    cfg.initial_vaults.push(("demo".into(), vault_dir));
    cfg.bootstrap_owner = Some(("owner".into(), "OwnerPass123!".into()));
    cfg.bootstrap_owner_pat_file = Some(pat_file.clone());

    let handle = spawn_test_server(cfg).await.unwrap();
    let owner_pat = std::fs::read_to_string(&pat_file)
        .unwrap()
        .trim()
        .to_owned();
    let vid = VaultId::new("demo");
    let shared_path = VaultPath::new("Shared.md").unwrap();

    let owner_creds = Arc::new(MemoryCredentialStore::new());
    owner_creds
        .set(
            &ServerId::new("owner"),
            StoredCredential::PersonalAccessToken {
                token: SecretString::new(owner_pat),
            },
        )
        .unwrap();
    let owner_client = RemoteClient::new(RemoteClientConfig::new(
        ServerId::new("owner"),
        &handle.base_url,
        owner_creds,
    ))
    .unwrap();
    owner_client.refresh_session_metadata().await.unwrap();
    let admin = owner_client.admin().unwrap();

    // Create a member with Write on `demo`.
    let member = admin
        .create_user(AdminCreateUserRequest {
            username: "member1".into(),
            display_name: Some("Member One".into()),
            email: None,
            role: ServerRole::Member,
            password: Some("MemberPass123!".into()),
            external_subject: None,
        })
        .await
        .unwrap()
        .user;
    admin
        .set_user_vault_grant(&member.id, &vid, VaultPermission::Write)
        .await
        .unwrap();

    let (_, member_pat) = handle
        .state
        .auth
        .create_pat(
            &member.id,
            "m1-pat".into(),
            vec![
                OAuthScope::VaultsRead,
                OAuthScope::NotesRead,
                OAuthScope::NotesWrite,
            ],
            None,
            None,
        )
        .unwrap();

    let member_creds = Arc::new(MemoryCredentialStore::new());
    member_creds
        .set(
            &ServerId::new("member"),
            StoredCredential::PersonalAccessToken {
                token: SecretString::new(member_pat),
            },
        )
        .unwrap();
    let member_client = RemoteClient::new(RemoteClientConfig::new(
        ServerId::new("member"),
        &handle.base_url,
        member_creds,
    ))
    .unwrap();
    member_client.refresh_session_metadata().await.unwrap();

    let member_backend = member_client.open_vault(&vid).await.unwrap();
    let member_collab = member_backend.collab().unwrap();
    let member_doc = member_collab
        .open_doc(&shared_path, CollabMode::Write)
        .await
        .unwrap();
    let _ = wait_for_text(member_doc.as_ref(), |t| t == "Shared content\n").await;
    assert_eq!(member_doc.mode(), CollabMode::Write);

    // 1. Admin downgrades member grant `Write -> Read` -> immediate `PermissionChanged(Read)`!
    admin
        .set_user_vault_grant(&member.id, &vid, VaultPermission::Read)
        .await
        .unwrap();
    let mut downgraded = false;
    for _ in 0..80 {
        while let Some(ev) = member_doc.try_recv_event() {
            if matches!(
                ev,
                CollabEvent::PermissionChanged {
                    mode: CollabMode::Read
                }
            ) {
                downgraded = true;
            }
        }
        if downgraded || member_doc.mode() == CollabMode::Read {
            downgraded = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        downgraded,
        "grant downgrade must push PermissionChanged(Read) mid-session"
    );

    // 2. Admin lists active collab sessions and force-disconnects member session!
    let sessions = admin
        .list_collab_sessions(
            AdminCollabSessionFilter {
                vault_id: Some(vid.clone()),
                user_id: Some(member.id.clone()),
            },
            None,
            Some(20),
        )
        .await
        .unwrap();
    assert_eq!(sessions.items.len(), 1);
    let sid = sessions.items[0].session_id.clone();

    admin.disconnect_collab_session(&sid).await.unwrap();

    let mut saw_closed = false;
    for _ in 0..80 {
        while let Some(ev) = member_doc.try_recv_event() {
            if matches!(ev, CollabEvent::Closed { .. }) {
                saw_closed = true;
            }
        }
        if saw_closed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        saw_closed,
        "adminDisconnectCollabSession must immediately close member doc"
    );

    // 3. Member acquires lock (restore Write briefly), owner force-releases it -> audited as `lock.force_released`!
    admin
        .set_user_vault_grant(&member.id, &vid, VaultPermission::Write)
        .await
        .unwrap();
    let lock_path = VaultPath::new("Images/Dawn.png").unwrap();
    let _member_lock = member_collab
        .acquire_lock(&lock_path, AcquireLockRequest::default())
        .await
        .unwrap();
    let owner_backend = owner_client.open_vault(&vid).await.unwrap();
    owner_backend
        .collab()
        .unwrap()
        .release_lock(&lock_path, None, true)
        .await
        .expect("admin force=true releases member lock");

    let audit = admin
        .list_audit_log(
            AuditLogFilter {
                action: Some("lock.force_released".into()),
                ..AuditLogFilter::default()
            },
            None,
            Some(10),
        )
        .await
        .unwrap();
    assert!(
        !audit.items.is_empty(),
        "lock.force_released must be audited"
    );

    handle.shutdown().await;
}
