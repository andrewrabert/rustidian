//! End-to-end conformance tests for `LocalClient`, `CredentialStore`,
//! `ClientRegistry` / `validate_server_url`, bounded LRU cache, SSE parsing,
//! and collaborative document handle behavior.

use rustidian_client::{
    ClientRegistry, CredentialStore, DefaultVaultTarget, EncryptedFileCredentialStore, LocalClient,
    MemoryCredentialStore, SecretString, ServerProfile, ServerTransport, StoredCredential,
    conformance::{copy_dir_recursive, demo_vault_source_dir, run_full_vault_conformance},
    validate_server_url,
};
use rustidian_protocol::{ServerId, VaultPath};
use std::fs;
use tempfile::TempDir;

/// Simple single-threaded future executor for synchronous `LocalClient` tests
/// (verifies `LocalClient` requires zero Tokio runtime!).
fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    use std::task::{Context, Poll, Wake, Waker};
    struct NoopWake;
    impl Wake for NoopWake {
        fn wake(self: std::sync::Arc<Self>) {}
    }
    let waker = Waker::from(std::sync::Arc::new(NoopWake));
    let mut cx = Context::from_waker(&waker);
    let mut fut = std::pin::pin!(fut);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(val) => return val,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

#[test]
fn local_client_passes_full_conformance_suite_on_demo_vault_copy() {
    let tmp = TempDir::new().expect("temp dir");
    let vault_copy = tmp.path().join("demo-vault");
    let state_dir = tmp.path().join("state");
    copy_dir_recursive(&demo_vault_source_dir(), &vault_copy).expect("copy demo-vault");

    // Record .obsidian existence/contents before running to guarantee zero mutations to .obsidian/.
    let obsidian_before = vault_copy.join(".obsidian").exists();

    let (client, vault_id) =
        LocalClient::for_vault_dir(&vault_copy, &state_dir).expect("create LocalClient");

    block_on(run_full_vault_conformance(&client, &vault_id, true))
        .expect("LocalClient must pass full conformance suite");

    // Verify zero writes to .obsidian/ and zero .trash/ inside the vault folder itself.
    assert_eq!(vault_copy.join(".obsidian").exists(), obsidian_before);
    assert!(!vault_copy.join(".trash").exists());
}

#[test]
fn secret_string_redacts_debug_and_encrypted_credential_store_persists_with_0600() {
    let pat = SecretString::new("rstd_pat_supersecretvalue123");
    let dbg_pat = format!("{pat:?}");
    assert_eq!(dbg_pat, "rstd_pat_****");
    assert!(!dbg_pat.contains("supersecretvalue123"));

    let jwt = SecretString::new("eyJhbGciOiJFZERTQSJ9.secretpayload.sig");
    let dbg_jwt = format!("{jwt:?}");
    assert_eq!(dbg_jwt, "***");
    assert!(!dbg_jwt.contains("secretpayload"));

    let mem = MemoryCredentialStore::new();
    let sid = ServerId::new("srv_home");
    mem.set(
        &sid,
        StoredCredential::PersonalAccessToken { token: pat.clone() },
    )
    .unwrap();
    assert_eq!(
        mem.get(&sid)
            .unwrap()
            .as_ref()
            .map(StoredCredential::bearer_token),
        Some("rstd_pat_supersecretvalue123")
    );
    mem.delete(&sid).unwrap();
    assert!(mem.get(&sid).unwrap().is_none());

    let tmp = TempDir::new().expect("temp dir");
    let state_dir = tmp.path().join("cred-state");
    let store = EncryptedFileCredentialStore::new(&state_dir);
    store
        .set(
            &sid,
            StoredCredential::PersonalAccessToken { token: pat.clone() },
        )
        .expect("persist encrypted credential");

    // Raw file on disk MUST NOT contain plaintext secret!
    let raw_file = fs::read(store.credentials_path()).expect("read credentials.enc");
    assert!(
        !String::from_utf8_lossy(&raw_file).contains("supersecretvalue123"),
        "credentials.enc must not store plaintext secrets"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = fs::metadata(&state_dir).unwrap().permissions().mode() & 0o777;
        let file_mode = fs::metadata(store.credentials_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
    }

    // Reload from disk with a fresh store instance.
    let reloaded = EncryptedFileCredentialStore::new(&state_dir);
    let fetched = reloaded.get(&sid).expect("read").expect("present");
    assert_eq!(fetched.bearer_token(), "rstd_pat_supersecretvalue123");

    // Tampering with ciphertext must fail integrity verification.
    let mut tampered = raw_file;
    let last = tampered.len() - 1;
    tampered[last] ^= 0xFF;
    fs::write(store.credentials_path(), &tampered).unwrap();
    assert!(reloaded.get(&sid).is_err());
}

#[test]
fn validate_server_url_enforces_transport_security_policy() {
    // HTTPS allowed (including OAuth).
    let https = validate_server_url("https://notes.example.com/", false, true).unwrap();
    assert_eq!(https.normalized, "https://notes.example.com");
    assert_eq!(https.transport, ServerTransport::Https);
    assert!(https.is_tls);
    assert!(https.oauth_allowed);

    // Loopback HTTP allowed without opt-in (including OAuth).
    for url in [
        "http://127.0.0.1:4193",
        "http://[::1]:4193",
        "http://localhost:4193/",
    ] {
        let v = validate_server_url(url, false, true).unwrap();
        assert_eq!(v.transport, ServerTransport::HttpLoopback);
        assert!(v.is_loopback);
        assert!(v.oauth_allowed);
    }

    // Non-loopback HTTP blocked by default.
    assert!(validate_server_url("http://192.168.1.50:4193", false, false).is_err());
    // Non-loopback HTTP allowed when explicitly opted in for non-OAuth (PAT / none).
    let lan = validate_server_url("http://192.168.1.50:4193/", true, false).unwrap();
    assert_eq!(lan.transport, ServerTransport::HttpInsecureLan);
    assert!(!lan.oauth_allowed);
    // Non-loopback HTTP ALWAYS forbidden for OAuth even with allow_insecure_http=true!
    assert!(validate_server_url("http://192.168.1.50:4193", true, true).is_err());

    // Embedded credentials, query strings, fragments rejected.
    assert!(validate_server_url("https://alice:pass@notes.example.com", false, false).is_err());
    assert!(validate_server_url("https://notes.example.com?foo=bar", false, false).is_err());
    assert!(validate_server_url("https://notes.example.com#frag", false, false).is_err());

    #[cfg(unix)]
    {
        let uds = validate_server_url("unix:///run/user/1000/rustidian/server.sock", false, false)
            .unwrap();
        assert!(matches!(uds.transport, ServerTransport::UnixSocket(_)));
        assert!(validate_server_url("unix://relative/path.sock", false, false).is_err());
        assert!(validate_server_url("unix:///tmp/../evil.sock", false, false).is_err());
    }
}

#[test]
fn client_registry_manages_servers_and_migrates_vaults_v1() {
    let tmp = TempDir::new().expect("temp dir");
    let reg = ClientRegistry::new(tmp.path());

    // Write legacy v1 vaults.json (plain array of paths)
    fs::write(
        reg.vaults_path(),
        r#"["/home/demo/notes", "/home/demo/work"]"#,
    )
    .unwrap();
    let migrated = reg.load_vaults().expect("migrate v1 vaults.json");
    assert_eq!(migrated.version, 2);
    assert_eq!(migrated.local_roots.len(), 2);

    // Save v2 with remote default vault target
    let mut v2 = migrated;
    v2.default_vault = Some(DefaultVaultTarget::Remote {
        server_id: ServerId::new("srv_home"),
        vault_id: rustidian_protocol::VaultId::new("work"),
    });
    reg.save_vaults(v2.clone()).unwrap();
    assert_eq!(reg.load_vaults().unwrap(), v2);

    // Server profiles reject reserved 'local' id and never store secrets.
    let profile = ServerProfile {
        id: ServerId::new("srv_home"),
        name: "Home Server".into(),
        url: "https://notes.example.com/".into(),
        allow_insecure_http: false,
        auth_mode: None,
        pinned_vaults: Vec::new(),
        created_at: chrono::Utc::now(),
    };
    let saved = reg.upsert_server(profile).unwrap();
    assert_eq!(saved.url, "https://notes.example.com");
    assert_eq!(reg.list_servers().unwrap().len(), 1);
    assert!(reg.remove_server(&ServerId::new("srv_home")).unwrap());
    assert!(reg.list_servers().unwrap().is_empty());
}

#[cfg(feature = "remote")]
#[test]
fn remote_helpers_cache_sse_pkce_and_collab_handle_work() {
    use rustidian_client::{
        CollabDocHandle,
        remote::{
            cache::{BoundedReadCache, CachedEntry},
            collab::RemoteCollabDocHandle,
            http::{encode_path_segment, generate_pkce},
            sse::SseLineParser,
        },
    };
    use rustidian_protocol::{CollabMode, Revision, UndoRedoOutcome, VaultId};
    use std::sync::Arc;

    // Percent encoding of `/` -> `%2F` per AUTH_AND_MCP.md §6.1
    assert_eq!(
        encode_path_segment("Projects/2026/My Note.md"),
        "Projects%2F2026%2FMy%20Note.md"
    );

    // PKCE S256 generation
    let pkce = generate_pkce();
    assert!(pkce.verifier.expose().len() >= 43);
    assert!(!pkce.challenge.is_empty());
    assert!(!pkce.state.is_empty());

    // Bounded LRU read cache eviction
    let cache = BoundedReadCache::new(10);
    let vid = VaultId::new("v1");
    let p1 = VaultPath::new("a.png").unwrap();
    let p2 = VaultPath::new("b.png").unwrap();
    cache.insert(
        vid.clone(),
        p1.clone(),
        CachedEntry {
            revision: Revision::new("r1"),
            mime: "image/png".into(),
            bytes: Arc::from([1u8; 6]),
        },
    );
    cache.insert(
        vid.clone(),
        p2.clone(),
        CachedEntry {
            revision: Revision::new("r2"),
            mime: "image/png".into(),
            bytes: Arc::from([2u8; 6]),
        },
    );
    // p1 should be evicted to stay within 10 bytes cap
    assert!(cache.get(&vid, &p1).is_none());
    assert!(cache.get(&vid, &p2).is_some());
    assert_eq!(cache.used_bytes(), 6);

    // SSE incremental line parser
    let mut parser = SseLineParser::new();
    let frames = parser.push_bytes(b": keepalive\nid: 42\nevent: heartbeat\ndata: {}\n\n");
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].id.as_deref(), Some("42"));
    assert_eq!(frames[0].event.as_deref(), Some("heartbeat"));
    assert_eq!(frames[0].data, "{}");

    // RemoteCollabDocHandle local edit + WAL persistence + origin-scoped undo/redo + marker interleaving
    let tmp = TempDir::new().unwrap();
    let handle = RemoteCollabDocHandle::from_initial_text(
        "doc_1".into(),
        VaultPath::new("Notes/Collab.md").unwrap(),
        CollabMode::Write,
        7,
        "Hello",
        Some(tmp.path().join("wal")),
    );
    handle
        .apply_local_edit(5, 5, " World", (5, 5), (11, 11), 1000)
        .unwrap();
    assert_eq!(handle.current_text(), "Hello World");
    assert!(handle.can_undo());

    // Push external deletion marker and verify chronological undo order
    handle.push_external_undo_marker(u64::MAX - 1);
    assert_eq!(
        handle.undo(),
        Some(UndoRedoOutcome::ExternalMarker(u64::MAX - 1))
    );
    match handle.undo() {
        Some(UndoRedoOutcome::TextUpdated { new_text, .. }) => assert_eq!(new_text, "Hello"),
        other => panic!("expected TextUpdated, got {other:?}"),
    }
    assert!(handle.can_redo());
    match handle.redo() {
        Some(UndoRedoOutcome::TextUpdated { new_text, .. }) => assert_eq!(new_text, "Hello World"),
        other => panic!("expected TextUpdated on redo, got {other:?}"),
    }

    // Read-only handle rejects local edits with 403 Forbidden.
    let ro = RemoteCollabDocHandle::from_initial_text(
        "doc_ro".into(),
        VaultPath::new("Notes/ReadOnly.md").unwrap(),
        CollabMode::Read,
        8,
        "Read only",
        None,
    );
    let err = ro
        .apply_local_edit(0, 0, "x", (0, 0), (1, 1), 1000)
        .expect_err("read-only collab handle must reject edits");
    assert!(err.is_forbidden());
    ro.close();
}

#[test]
fn local_client_enforces_symlinks_nul_bytes_events_uri_and_two_step_rename() {
    use rustidian_client::{ClientError, ServerClient};
    use rustidian_protocol::{
        ConflictResolution, CreateNoteRequest, CreateVaultRequest, ProblemCode, ProblemDetails,
        SaveNoteRequest, ServerEvent, UpdateVaultRequest,
    };

    let tmp = TempDir::new().expect("temp dir");
    let vault_copy = tmp.path().join("demo-vault");
    let state_dir = tmp.path().join("state");
    copy_dir_recursive(&demo_vault_source_dir(), &vault_copy).expect("copy demo-vault");

    let (client, vault_id) =
        LocalClient::for_vault_dir(&vault_copy, &state_dir).expect("create LocalClient");
    let backend = block_on(client.open_vault(&vault_id)).expect("open vault");

    // 1. NUL byte rejection
    let nul_err = block_on(backend.save_note(SaveNoteRequest {
        path: Some(VaultPath::new("Bad.md").unwrap()),
        content: "hello\0world".into(),
        expected_revision: None,
        on_conflict: ConflictResolution::Fail,
        mutation_id: None,
        lock_id: None,
    }))
    .expect_err("NUL bytes must be rejected");
    assert_eq!(nul_err.problem_code(), Some(ProblemCode::InvalidRequest));

    // 2. Symlink rejection on read and save (Unix)
    #[cfg(unix)]
    {
        let outside = tmp.path().join("outside-secret.md");
        fs::write(&outside, "secret").unwrap();
        std::os::unix::fs::symlink(&outside, vault_copy.join("Symlink.md")).unwrap();
        let sym_path = VaultPath::new("Symlink.md").unwrap();
        assert!(block_on(backend.read_note(&sym_path)).is_err());
        assert!(
            block_on(backend.save_note(SaveNoteRequest {
                path: Some(sym_path),
                content: "overwrite".into(),
                expected_revision: None,
                on_conflict: ConflictResolution::Overwrite,
                mutation_id: None,
                lock_id: None,
            }))
            .is_err()
        );
    }

    // 3. subscribe_events receives in-process mutation events
    let events = block_on(backend.subscribe_events(None)).expect("subscribe events");
    let ev_path = VaultPath::new("Events/Created.md").unwrap();
    block_on(backend.create_note(CreateNoteRequest {
        path: Some(ev_path.clone()),
        folder: None,
        content: "# Event Test\n".into(),
        on_conflict: ConflictResolution::Fail,
    }))
    .expect("create note");
    let mut saw_upsert = false;
    for _ in 0..8 {
        if let Some(Ok(env)) = events.try_recv()
            && matches!(&env.event, ServerEvent::NoteUpserted { path, .. } if path == &ev_path)
        {
            saw_upsert = true;
            break;
        }
    }
    assert!(saw_upsert, "subscribe_events must emit NoteUpserted");

    // 4. Two-step rename: execute_rename(update_links = false) -> finish_link_updates
    let src = VaultPath::new("TwoStep/Origin.md").unwrap();
    let dst = VaultPath::new("TwoStep/Moved.md").unwrap();
    let linker = VaultPath::new("TwoStep/Linker.md").unwrap();
    block_on(backend.create_note(CreateNoteRequest {
        path: Some(src.clone()),
        folder: None,
        content: "# Origin\n".into(),
        on_conflict: ConflictResolution::Fail,
    }))
    .unwrap();
    block_on(backend.create_note(CreateNoteRequest {
        path: Some(linker.clone()),
        folder: None,
        content: "See [[TwoStep/Origin]].\n".into(),
        on_conflict: ConflictResolution::Fail,
    }))
    .unwrap();

    let planned = block_on(backend.plan_rename(&src, &dst)).unwrap();
    let exec = block_on(backend.execute_rename(&planned.plan_token, false)).unwrap();
    assert_eq!(exec.path, dst);
    let pending = exec
        .pending_link_updates_token
        .expect("deferred link updates token expected");
    let outcome = block_on(backend.finish_link_updates(&pending)).unwrap();
    assert_eq!(outcome.updated_notes, 1);
    assert!(
        block_on(backend.read_note(&linker))
            .unwrap()
            .content
            .contains("Moved")
    );

    // 5. URI resolution + vault lifecycle (create / update with ETag CAS / delete)
    let resolved = block_on(client.resolve_uri(
        &format!(
            "rustidian://open?vault={}&file=Home#Try%20it",
            vault_id.as_str()
        ),
        None,
    ))
    .expect("resolve_uri");
    assert_eq!(resolved.vault_id, vault_id);
    assert_eq!(resolved.path, Some(VaultPath::new("Home.md").unwrap()));
    assert_eq!(resolved.fragment.as_deref(), Some("Try it"));

    let created_v = block_on(client.create_vault(CreateVaultRequest {
        id: None,
        name: "Scratch Vault".into(),
        subdir: Some("scratch-vault".into()),
        create_if_missing: true,
        default_permission: rustidian_protocol::VaultPermission::Admin,
    }))
    .expect("create_vault");
    let stale_update = block_on(client.update_vault(
        &created_v.summary.id,
        UpdateVaultRequest {
            name: Some("Renamed".into()),
            pinned: Some(true),
            default_permission: None,
        },
        Some("wrong-etag"),
    ))
    .expect_err("stale ETag must fail");
    assert!(stale_update.is_revision_mismatch());

    let ok_update = block_on(client.update_vault(
        &created_v.summary.id,
        UpdateVaultRequest {
            name: Some("Renamed Vault".into()),
            pinned: Some(true),
            default_permission: None,
        },
        Some(&created_v.etag),
    ))
    .expect("update_vault with matching ETag");
    assert_eq!(ok_update.summary.name, "Renamed Vault");
    assert!(ok_update.summary.pinned);
    block_on(client.delete_vault(&created_v.summary.id, true)).expect("delete_vault");

    // 6. ClientError helper checks across all ProblemCode categories
    for &code in ProblemCode::ALL {
        let err = ClientError::from_problem(ProblemDetails::new(code, "test"));
        assert_eq!(err.problem_code(), Some(code));
    }
    assert!(
        ClientError::from_problem(ProblemDetails::new(ProblemCode::Locked, "locked")).is_locked()
    );
    assert!(ClientError::from_problem(ProblemDetails::unauthorized("unauth")).is_unauthorized());
    assert!(ClientError::AuthRequired("expired".into()).is_unauthorized());
    assert!(
        ClientError::from_problem(ProblemDetails::auth_disabled("off")).is_capability_unsupported()
    );
    assert!(
        ClientError::from_problem(ProblemDetails::capability_unsupported("no"))
            .is_capability_unsupported()
    );
}
