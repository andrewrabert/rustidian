//! End-to-end 4-surface interoperability and parity conformance test
//! (`docs/specs/SURFACE_PARITY.md` §6.3).
//!
//! Spawns ONE live `rustidian-server` (`auth_mode = "oauth2-embedded"`) against a disposable
//! copy of `demo-vault/` (seeded with a read-only `.obsidian/` directory) and exercises all four
//! non-display surfaces simultaneously against the exact same vault and note:
//! - **Surface A** — Rust `RemoteClient` + `RemoteCollabClient` (GUI's exact backend seam,
//!   live `rustidian.collab.v1` WebSocket CRDT session as `alice` / `owner`)
//! - **Surface B** — HTTP REST API (`/v1/*`): `PATCH` (`patchNote`), advisory lock + `423 Locked`
//!   on an attachment, stale `If-Match` `412 revision_mismatch` with `active_collab_session: true`,
//!   and `/v1/admin/audit-log`
//! - **Surface C** — MCP Streamable HTTP (`/mcp`, typed via `rmcp::model`): `initialize`,
//!   `tools/list` (exact `120` tools for `owner` and `102` for `member`, zero `/v1/me/password`),
//!   `note_patch`, `note_read`, `presence_set`, `locks_list`, and `resources/read`
//!   (`rustidian://vault/demo/note/...`)
//! - **Surface D** — `rustidian-cli` binary (`CARGO_BIN_EXE_rustidian-cli`): `note read --raw`,
//!   `note patch`, `collab status`, `collab flush`, `lock list`, `admin audit list --json`,
//!   and `mcp serve --stdio`
//!
//! Final invariant assertions:
//! - All 4 surfaces observe bit-identical converged UTF-8 Markdown bytes matching the on-disk file.
//! - ZERO CRDT sidecar files exist anywhere inside `<temp-vault>/` or `<temp-vault>/.obsidian/`.
//! - `<temp-vault>/.obsidian/` has ZERO modifications.
//! - `/v1/admin/audit-log` captured all key security & admin events.

use reqwest::StatusCode;
use rmcp::model::{
    CallToolResult, InitializeResult, ListToolsResult, ReadResourceResult, ResourceContents,
};
use rustidian_client::{
    ServerClient,
    conformance::{copy_dir_recursive, demo_vault_source_dir},
    credentials::{CredentialStore, MemoryCredentialStore, SecretString, StoredCredential},
    remote::{RemoteClient, RemoteClientConfig},
    traits::CollabDocHandle,
};
use rustidian_protocol::{
    AdminCreateUserRequest, AuthMode, CollabMode, OAuthScope, ServerId, ServerRole, VaultId,
    VaultPath, VaultPermission,
};
use rustidian_server::{
    ServerConfig, auth::ResourceKind, mcp::catalog::catalog, spawn_test_server,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::Arc,
    time::Duration,
};
use tempfile::{TempDir, tempdir};

const CLI_BIN: &str = env!("CARGO_BIN_EXE_rustidian-cli");

struct CliEnv {
    _root: TempDir,
    home: PathBuf,
    xdg_config: PathBuf,
    xdg_data: PathBuf,
    xdg_state: PathBuf,
    base_args: Vec<String>,
    token: String,
}

impl CliEnv {
    fn new(server_url: &str, vault_id: &str, token: &str) -> Self {
        let root = tempdir().expect("create isolated XDG tempdir");
        let home = root.path().join("home");
        let xdg_config = root.path().join("config");
        let xdg_data = root.path().join("data");
        let xdg_state = root.path().join("state");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&xdg_config).unwrap();
        fs::create_dir_all(&xdg_data).unwrap();
        fs::create_dir_all(&xdg_state).unwrap();
        Self {
            _root: root,
            home,
            xdg_config,
            xdg_data,
            xdg_state,
            base_args: vec![
                "--server".into(),
                server_url.to_owned(),
                "--vault".into(),
                vault_id.to_owned(),
            ],
            token: token.to_owned(),
        }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(CLI_BIN);
        c.env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.xdg_config)
            .env("XDG_DATA_HOME", &self.xdg_data)
            .env("XDG_STATE_HOME", &self.xdg_state)
            .env("NO_COLOR", "1")
            .env("RUSTIDIAN_TOKEN", &self.token);
        c.args(&self.base_args);
        c.args(args);
        c
    }

    fn cmd_server_only(&self, args: &[&str]) -> Command {
        let mut c = Command::new(CLI_BIN);
        c.env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.xdg_config)
            .env("XDG_DATA_HOME", &self.xdg_data)
            .env("XDG_STATE_HOME", &self.xdg_state)
            .env("NO_COLOR", "1")
            .env("RUSTIDIAN_TOKEN", &self.token);
        c.args(&self.base_args[..2]);
        c.args(args);
        c
    }

    fn run_ok_json_server_only(&self, args: &[&str]) -> Value {
        let mut full = args.to_vec();
        full.push("--json");
        let out = self
            .cmd_server_only(&full)
            .output()
            .expect("spawn rustidian-cli");
        assert_eq!(
            out.status.code(),
            Some(0),
            "CLI {:?} failed:\nstdout:\n{}\nstderr:\n{}",
            full,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid JSON from CLI {:?} ({e}):\n{}",
                full,
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().expect("spawn rustidian-cli")
    }

    fn run_ok_json(&self, args: &[&str]) -> Value {
        let mut full = args.to_vec();
        full.push("--json");
        let out = self.run(&full);
        assert_eq!(
            out.status.code(),
            Some(0),
            "CLI {:?} failed:\nstdout:\n{}\nstderr:\n{}",
            full,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid JSON from CLI {:?} ({e}):\n{}",
                full,
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }
}

async fn parse_mcp_http_response(resp: reqwest::Response) -> Value {
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let text = resp.text().await.expect("read MCP HTTP response");
    if ct.contains("text/event-stream") {
        let mut last_json: Option<Value> = None;
        for line in text.lines() {
            if let Some(data) = line.strip_prefix("data:") {
                let trimmed = data.trim();
                if !trimmed.is_empty()
                    && let Ok(v) = serde_json::from_str::<Value>(trimmed)
                {
                    last_json = Some(v);
                }
            }
        }
        last_json.unwrap_or_else(|| panic!("expected JSON-RPC frame in SSE body, got: {text}"))
    } else {
        serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("expected JSON response ({e}), got: {text}"))
    }
}

struct McpStreamableClient {
    http: reqwest::Client,
    url: String,
    session_id: Option<String>,
    protocol_version: String,
    bearer: String,
}

impl McpStreamableClient {
    fn new(base_url: &str, bearer: String) -> Self {
        Self {
            http: reqwest::Client::new(),
            url: format!("{base_url}/mcp"),
            session_id: None,
            protocol_version: "2025-11-25".into(),
            bearer,
        }
    }

    async fn initialize(&mut self) -> InitializeResult {
        let resp = self
            .http
            .post(&self.url)
            .bearer_auth(&self.bearer)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": self.protocol_version,
                    "capabilities": {},
                    "clientInfo": { "name": "four-surface-parity", "version": "1.0.0" }
                }
            }))
            .send()
            .await
            .expect("POST /mcp initialize");
        assert_eq!(resp.status(), StatusCode::OK);
        let sid = resp
            .headers()
            .get("mcp-session-id")
            .expect("Mcp-Session-Id header")
            .to_str()
            .unwrap()
            .to_owned();
        self.session_id = Some(sid);
        let body = parse_mcp_http_response(resp).await;
        let init: InitializeResult = serde_json::from_value(body["result"].clone())
            .expect("deserialize rmcp::model::InitializeResult");

        let nresp = self
            .http
            .post(&self.url)
            .bearer_auth(&self.bearer)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", &self.protocol_version)
            .header("Mcp-Session-Id", self.session_id.as_deref().unwrap())
            .json(&json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized"
            }))
            .send()
            .await
            .expect("POST /mcp notifications/initialized");
        assert_eq!(nresp.status(), StatusCode::ACCEPTED);
        init
    }

    async fn rpc(&self, id: u64, method: &str, params: Value) -> Value {
        let resp = self
            .http
            .post(&self.url)
            .bearer_auth(&self.bearer)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", &self.protocol_version)
            .header("Mcp-Session-Id", self.session_id.as_deref().unwrap())
            .json(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params
            }))
            .send()
            .await
            .expect("POST /mcp rpc");
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "MCP {method} returned {}",
            resp.status()
        );
        let body = parse_mcp_http_response(resp).await;
        assert!(
            body.get("error").is_none(),
            "unexpected JSON-RPC error for {method}: {body}"
        );
        body["result"].clone()
    }

    async fn list_tools(&self, id: u64) -> ListToolsResult {
        let res = self.rpc(id, "tools/list", json!({})).await;
        serde_json::from_value(res).expect("deserialize rmcp::model::ListToolsResult")
    }

    async fn call_tool(&self, id: u64, name: &str, arguments: Value) -> CallToolResult {
        let res = self
            .rpc(
                id,
                "tools/call",
                json!({ "name": name, "arguments": arguments }),
            )
            .await;
        serde_json::from_value(res).expect("deserialize rmcp::model::CallToolResult")
    }

    async fn read_resource(&self, id: u64, uri: &str) -> ReadResourceResult {
        let res = self.rpc(id, "resources/read", json!({ "uri": uri })).await;
        serde_json::from_value(res).expect("deserialize rmcp::model::ReadResourceResult")
    }
}

async fn wait_for_ws_text(
    handle: &dyn CollabDocHandle,
    predicate: impl Fn(&str) -> bool,
) -> String {
    for _ in 0..200 {
        while handle.try_recv_event().is_some() {}
        let text = handle.current_text();
        if predicate(&text) {
            return text;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    handle.current_text()
}

fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(base: &Path, cur: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(cur).expect("read dir") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            let rel = path.strip_prefix(base).unwrap().to_path_buf();
            if entry.file_type().unwrap().is_dir() {
                walk(base, &path, out);
            } else {
                out.insert(rel, fs::read(&path).expect("read file"));
            }
        }
    }
    let mut map = BTreeMap::new();
    walk(root, root, &mut map);
    map
}

fn collect_all_paths(root: &Path) -> Vec<PathBuf> {
    fn walk(base: &Path, cur: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(cur).expect("read dir") {
            let entry = entry.expect("entry");
            let path = entry.path();
            out.push(path.strip_prefix(base).unwrap().to_path_buf());
            if entry.file_type().unwrap().is_dir() {
                walk(base, &path, out);
            }
        }
    }
    let mut paths = Vec::new();
    walk(root, root, &mut paths);
    paths
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn four_surface_live_interoperability_and_parity() {
    // =========================================================================
    // 0. Disposable vault setup (with seeded read-only `.obsidian/` directory)
    // =========================================================================
    let tmp = tempdir().expect("create test tempdir");
    let vault_dir = tmp.path().join("demo-vault");
    let state_dir = tmp.path().join("server-state");
    let pat_file = tmp.path().join("alice.pat");
    copy_dir_recursive(&demo_vault_source_dir(), &vault_dir).unwrap();

    // Seed `.obsidian/` so we can assert ZERO writes/modifications to it across all 4 surfaces.
    let obsidian_dir = vault_dir.join(".obsidian");
    fs::create_dir_all(&obsidian_dir).unwrap();
    fs::write(
        obsidian_dir.join("app.json"),
        b"{\n  \"alwaysUpdateLinks\": true,\n  \"attachmentFolderPath\": \"Assets\"\n}\n",
    )
    .unwrap();
    fs::write(
        obsidian_dir.join("appearance.json"),
        b"{\n  \"baseFontSize\": 16\n}\n",
    )
    .unwrap();
    let obsidian_before = snapshot_tree(&obsidian_dir);

    // Seed shared note and binary attachment inside the disposable vault.
    let note_rel = "FourSurface.md";
    let baseline_md = "# Four-Surface Parity\nBaseline line\n";
    fs::write(vault_dir.join(note_rel), baseline_md).unwrap();

    let att_rel = "Assets/diagram.bin";
    fs::create_dir_all(vault_dir.join("Assets")).unwrap();
    let initial_bin = b"\x89PNG\r\n\x1a\n\x00initial-binary-payload\xff";
    fs::write(vault_dir.join(att_rel), initial_bin).unwrap();

    // Boot ONE live `rustidian-server` in `oauth2-embedded` mode.
    let mut cfg = ServerConfig::loopback(state_dir);
    cfg.listen_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.auth_mode = AuthMode::OAuth2Embedded;
    cfg.initial_vaults.push(("demo".into(), vault_dir.clone()));
    cfg.bootstrap_owner = Some(("alice".into(), "AliceOwnerPass123!".into()));
    cfg.bootstrap_owner_pat_file = Some(pat_file.clone());

    let handle = spawn_test_server(cfg)
        .await
        .expect("spawn oauth2-embedded server");
    let alice_pat = fs::read_to_string(&pat_file).unwrap().trim().to_owned();
    let vid = VaultId::new("demo");
    let note_path = VaultPath::new(note_rel).unwrap();

    // =========================================================================
    // Surface A — Rust `RemoteClient` + `RemoteCollabClient` (GUI backend seam)
    // =========================================================================
    let alice_creds = Arc::new(MemoryCredentialStore::new());
    alice_creds
        .set(
            &ServerId::new("alice-gui"),
            StoredCredential::PersonalAccessToken {
                token: SecretString::new(alice_pat.clone()),
            },
        )
        .unwrap();
    let alice_client = RemoteClient::new(RemoteClientConfig::new(
        ServerId::new("alice-gui"),
        &handle.base_url,
        alice_creds,
    ))
    .unwrap();
    alice_client.refresh_session_metadata().await.unwrap();

    // Provision a `member` user (`bob`) via admin API so we can verify RBAC/MCP `102` tools
    // and cross-user advisory lock enforcement (`423 Locked` + audited `force=true` release).
    let admin = alice_client.admin().expect("owner has admin surface");
    let bob = admin
        .create_user(AdminCreateUserRequest {
            username: "bob".into(),
            display_name: Some("Bob Member".into()),
            email: Some("bob@example.test".into()),
            role: ServerRole::Member,
            password: Some("BobMemberPass123!".into()),
            external_subject: None,
        })
        .await
        .expect("create member bob")
        .user;
    admin
        .set_user_vault_grant(&bob.id, &vid, VaultPermission::Write)
        .await
        .expect("grant bob write access on demo");

    let (_, bob_pat) = handle
        .state
        .auth
        .create_pat(
            &bob.id,
            "bob-http-pat".into(),
            vec![
                OAuthScope::VaultsRead,
                OAuthScope::NotesRead,
                OAuthScope::NotesWrite,
                OAuthScope::ProfileRead,
            ],
            None,
            None,
        )
        .expect("create bob PAT");
    let mcp_resource = ResourceKind::Mcp.resource_uri(&handle.base_url);
    let (bob_mcp_jwt, _) = handle
        .state
        .auth
        .issue_access_token(
            &bob.id,
            &[
                OAuthScope::VaultsRead,
                OAuthScope::NotesRead,
                OAuthScope::NotesWrite,
                OAuthScope::ProfileRead,
            ],
            &mcp_resource,
            None,
            Some("bob-mcp-client"),
        )
        .expect("issue bob MCP JWT");

    // Open vault & live `rustidian.collab.v1` WS editor as `alice` (`owner`).
    let backend_a = alice_client
        .open_vault(&vid)
        .await
        .expect("open demo vault via RemoteClient");
    let collab_a = backend_a
        .collab()
        .expect("RemoteClient vault backend exposes CollabClient");
    let doc_a = collab_a
        .open_doc(&note_path, CollabMode::Write)
        .await
        .expect("open live WS CRDT editor");

    let synced_init = wait_for_ws_text(doc_a.as_ref(), |t| t == baseline_md).await;
    assert_eq!(synced_init, baseline_md);

    // Surface A live CRDT edit!
    let a_insert = "- [Surface A] GUI WS edit\n";
    let end_a = synced_init.len();
    doc_a
        .apply_local_edit(
            end_a,
            end_a,
            a_insert,
            (end_a, end_a),
            (end_a + a_insert.len(), end_a + a_insert.len()),
            1000,
        )
        .expect("apply live WS edit");

    let http = reqwest::Client::new();
    let note_url = format!("{}/v1/vaults/demo/notes/{note_rel}", handle.base_url);

    // Wait until the server's active `CollabRoom` reflects Surface A's WS delta.
    let mut rev_after_a = String::new();
    let mut text_after_a = String::new();
    for _ in 0..160 {
        let resp = http
            .get(&note_url)
            .bearer_auth(&alice_pat)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let etag = resp
            .headers()
            .get("etag")
            .expect("GET note must include ETag header")
            .to_str()
            .unwrap()
            .to_owned();
        let body: Value = resp.json().await.unwrap();
        let content = body["content"].as_str().unwrap().to_owned();
        if content.contains(a_insert) {
            rev_after_a = body["revision"].as_str().unwrap().to_owned();
            assert!(
                etag.contains(&rev_after_a),
                "ETag {etag} must match revision {rev_after_a}"
            );
            text_after_a = content;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        text_after_a.contains(a_insert),
        "HTTP GET must observe Surface A's live WS edit, got: {text_after_a:?}"
    );

    // =========================================================================
    // Surface B — HTTP REST API (`/v1/*`)
    // =========================================================================
    // 1. Stale `If-Match` PUT against active collab session returns `412 revision_mismatch`
    //    with `active_collab_session: true`!
    let stale_put = http
        .put(&note_url)
        .bearer_auth(&alice_pat)
        .header("If-Match", "\"sha256:0000000000000000\"")
        .json(&json!({
            "content": "stale overwrite attempt",
            "on_conflict": "fail"
        }))
        .send()
        .await
        .expect("stale PUT");
    assert_eq!(stale_put.status(), StatusCode::PRECONDITION_FAILED);
    let stale_prob: Value = stale_put.json().await.unwrap();
    assert_eq!(stale_prob["code"], "revision_mismatch");
    assert_eq!(
        stale_prob["active_collab_session"], true,
        "412 against live CRDT room must report active_collab_session=true: {stale_prob}"
    );
    assert!(stale_prob["active_editors_count"].as_u64().unwrap_or(0) >= 1);

    // 2. Concurrent `PATCH /v1/vaults/demo/notes/{path}` (`patchNote` with agent origin hint).
    let b_insert = "- [Surface B] HTTP REST patch\n";
    let b_pos = text_after_a.len();
    let patch_http = http
        .patch(&note_url)
        .bearer_auth(&alice_pat)
        .json(&json!({
            "base_revision": rev_after_a,
            "edits": [{
                "start_byte": b_pos,
                "end_byte": b_pos,
                "replacement": b_insert
            }],
            "origin_hint": "http-rest-agent",
            "strict": true
        }))
        .send()
        .await
        .expect("HTTP PATCH note");
    assert_eq!(patch_http.status(), StatusCode::OK);
    assert!(patch_http.headers().get("etag").is_some());
    let patch_http_json: Value = patch_http.json().await.unwrap();
    assert_eq!(patch_http_json["merged_into_collab"], true);
    assert_eq!(patch_http_json["applied_edits"], 1);

    // Confirm Surface A's live WS editor receives Surface B's HTTP patch!
    let ws_after_b = wait_for_ws_text(doc_a.as_ref(), |t| t.contains(b_insert)).await;
    assert!(ws_after_b.contains(a_insert));
    assert!(ws_after_b.contains(b_insert));

    // 3. Acquire advisory lock on attachment `Assets/diagram.bin` as `bob`, test `423 Locked`
    //    without `X-Rustidian-Lock-Id`, and verify write WITH `X-Rustidian-Lock-Id` succeeds!
    let lock_url = format!("{}/v1/vaults/demo/locks/{att_rel}", handle.base_url);
    let att_url = format!("{}/v1/vaults/demo/attachments/{att_rel}", handle.base_url);

    let lock_resp = http
        .post(&lock_url)
        .bearer_auth(&bob_pat)
        .json(&json!({
            "ttl_seconds": 180,
            "reason": "Bob exclusive binary diagram edit"
        }))
        .send()
        .await
        .expect("POST acquire attachment lock");
    assert_eq!(lock_resp.status(), StatusCode::CREATED);
    let lock_json: Value = lock_resp.json().await.unwrap();
    let att_lock_id = lock_json["lock_id"].as_str().unwrap().to_owned();

    // `alice` writing attachment without `X-Rustidian-Lock-Id` -> `423 Locked`!
    let locked_att = http
        .put(&att_url)
        .bearer_auth(&alice_pat)
        .header("Content-Type", "application/octet-stream")
        .body(b"\x89PNG\r\n\x1a\n\x00blocked-write\xff".to_vec())
        .send()
        .await
        .expect("PUT locked attachment without lock header");
    assert_eq!(locked_att.status(), StatusCode::LOCKED);
    let locked_prob: Value = locked_att.json().await.unwrap();
    assert_eq!(locked_prob["code"], "locked");
    assert_eq!(locked_prob["lock"]["lock_id"], att_lock_id);

    // `bob` writing attachment WITH `X-Rustidian-Lock-Id` -> `200 OK`!
    let updated_bin = b"\x89PNG\r\n\x1a\n\x00locked-write-ok\xff".to_vec();
    let ok_att = http
        .put(&att_url)
        .bearer_auth(&bob_pat)
        .header("Content-Type", "application/octet-stream")
        .header("X-Rustidian-Lock-Id", &att_lock_id)
        .body(updated_bin.clone())
        .send()
        .await
        .expect("PUT locked attachment with lock header");
    assert_eq!(ok_att.status(), StatusCode::OK);

    // 4. Read `/v1/admin/audit-log` over HTTP REST as `alice` (`owner`).
    let http_audit_resp = http
        .get(format!("{}/v1/admin/audit-log?limit=50", handle.base_url))
        .bearer_auth(&alice_pat)
        .send()
        .await
        .expect("GET /v1/admin/audit-log");
    assert_eq!(http_audit_resp.status(), StatusCode::OK);
    let http_audit_early: Value = http_audit_resp.json().await.unwrap();
    let early_actions: Vec<&str> = http_audit_early["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["action"].as_str())
        .collect();
    assert!(
        early_actions.contains(&"admin.user.created"),
        "expected admin.user.created in audit log, got: {early_actions:?}"
    );
    assert!(
        early_actions.contains(&"admin.vault_grant.updated"),
        "expected admin.vault_grant.set in audit log, got: {early_actions:?}"
    );

    // =========================================================================
    // Surface C — MCP Streamable HTTP (`/mcp`, typed via `rmcp::model`)
    // =========================================================================
    let mut owner_mcp = McpStreamableClient::new(&handle.base_url, alice_pat.clone());
    let owner_init = owner_mcp.initialize().await;
    assert_eq!(owner_init.protocol_version.as_str(), "2025-11-25");

    let mut member_mcp = McpStreamableClient::new(&handle.base_url, bob_mcp_jwt.clone());
    let member_init = member_mcp.initialize().await;
    assert_eq!(member_init.protocol_version.as_str(), "2025-11-25");

    // Verify exact dynamic tool counts (`120` owner, `102` member) and ZERO `/v1/me/password`.
    let owner_tools = owner_mcp.list_tools(2).await;
    assert_eq!(
        owner_tools.tools.len(),
        120,
        "owner must see exactly 120 MCP tools"
    );
    let member_tools = member_mcp.list_tools(2).await;
    assert_eq!(
        member_tools.tools.len(),
        102,
        "member must see exactly 102 MCP tools"
    );
    assert!(
        member_tools
            .tools
            .iter()
            .all(|t| !t.name.starts_with("admin_")),
        "member must not see admin_* tools"
    );
    for tool in &owner_tools.tools {
        assert_ne!(
            tool.name.as_ref(),
            "account_password_change",
            "password change must never be exposed via MCP"
        );
        assert!(
            !tool.name.contains("password") || tool.name.starts_with("admin_"),
            "self-service password tool must not exist on MCP: {}",
            tool.name
        );
    }
    assert!(
        catalog()
            .tools
            .iter()
            .all(|t| t.http_mapping.path != "/v1/me/password"),
        "MCP catalog must contain zero /v1/me/password mappings"
    );

    // `presence_set` via MCP
    let pres_res = owner_mcp
        .call_tool(
            3,
            "presence_set",
            json!({
                "vault_id": "demo",
                "path": note_rel,
                "mode": "editing",
                "activity_label": "MCP parity agent",
                "ttl_seconds": 60
            }),
        )
        .await;
    assert_ne!(pres_res.is_error, Some(true), "presence_set failed");

    // `locks_list` via MCP observes `bob`'s live attachment lock from Surface B!
    let locks_res = owner_mcp
        .call_tool(4, "locks_list", json!({ "vault_id": "demo" }))
        .await;
    assert_ne!(locks_res.is_error, Some(true), "locks_list failed");
    let locks_sc = locks_res
        .structured_content
        .as_ref()
        .expect("locks_list structuredContent");
    assert!(
        locks_sc["locks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["lock_id"] == att_lock_id && l["path"] == att_rel),
        "MCP locks_list must observe Surface B's attachment lock: {locks_sc}"
    );

    // `note_read` via MCP observes Surface A + Surface B edits!
    let read_res = owner_mcp
        .call_tool(
            5,
            "note_read",
            json!({ "vault_id": "demo", "path": note_rel }),
        )
        .await;
    assert_ne!(read_res.is_error, Some(true), "note_read failed");
    let read_sc = read_res
        .structured_content
        .as_ref()
        .expect("note_read structuredContent");
    let mcp_before_c = read_sc["content"].as_str().unwrap().to_owned();
    let rev_after_b = read_sc["revision"].as_str().unwrap().to_owned();
    assert!(mcp_before_c.contains(a_insert));
    assert!(mcp_before_c.contains(b_insert));

    // `note_patch` via MCP merges live into Surface A's active CRDT room!
    let c_insert = "- [Surface C] MCP note_patch\n";
    let c_pos = mcp_before_c.len();
    let patch_mcp = owner_mcp
        .call_tool(
            6,
            "note_patch",
            json!({
                "vault_id": "demo",
                "path": note_rel,
                "base_revision": rev_after_b,
                "edits": [{
                    "start_byte": c_pos,
                    "end_byte": c_pos,
                    "replacement": c_insert
                }],
                "origin_hint": "mcp-agent",
                "strict": true
            }),
        )
        .await;
    assert_ne!(
        patch_mcp.is_error,
        Some(true),
        "MCP note_patch failed: {patch_mcp:?}"
    );
    assert_eq!(
        patch_mcp.structured_content.as_ref().unwrap()["merged_into_collab"],
        true
    );

    // Wait for Surface A's live WS editor to receive Surface C's MCP patch!
    let ws_after_c = wait_for_ws_text(doc_a.as_ref(), |t| t.contains(c_insert)).await;
    assert!(ws_after_c.contains(a_insert));
    assert!(ws_after_c.contains(b_insert));
    assert!(ws_after_c.contains(c_insert));

    // `resources/read` (`rustidian://vault/demo/note/FourSurface.md`) via MCP!
    let res_uri = format!("rustidian://vault/demo/note/{note_rel}");
    let resource = owner_mcp.read_resource(7, &res_uri).await;
    assert_eq!(resource.contents.len(), 1);
    let mcp_resource_text = match &resource.contents[0] {
        ResourceContents::TextResourceContents {
            text, mime_type, ..
        } => {
            assert_eq!(mime_type.as_deref(), Some("text/markdown"));
            text.clone()
        }
        other => panic!("expected TextResourceContents, got {other:?}"),
    };
    assert_eq!(mcp_resource_text, ws_after_c);

    // =========================================================================
    // Surface D — `rustidian-cli` binary (`CARGO_BIN_EXE_rustidian-cli`)
    // =========================================================================
    let cli = CliEnv::new(&handle.base_url, "demo", &alice_pat);

    // 1. `note read --raw` observes exact converged bytes from Surfaces A + B + C!
    let raw_before_d = cli.run(&["note", "read", note_rel, "--raw"]);
    assert_eq!(
        raw_before_d.status.code(),
        Some(0),
        "CLI note read --raw failed: {}",
        String::from_utf8_lossy(&raw_before_d.stderr)
    );
    let cli_text_before_d = String::from_utf8(raw_before_d.stdout).unwrap();
    assert_eq!(cli_text_before_d, ws_after_c);

    // 2. `note patch` via CLI merges live into Surface A's active CRDT room!
    let meta_before_d = cli.run_ok_json(&["note", "read", note_rel, "--metadata-only"]);
    let rev_after_c = meta_before_d["revision"].as_str().unwrap().to_owned();
    let d_insert = "- [Surface D] CLI note patch\n";
    let d_pos = cli_text_before_d.len();
    let d_edit = format!("{d_pos}:{d_pos}:{d_insert}");
    let cli_patch = cli.run_ok_json(&[
        "note",
        "patch",
        note_rel,
        "--base-revision",
        &rev_after_c,
        "--edit",
        &d_edit,
        "--origin-hint",
        "cli-agent",
    ]);
    assert_eq!(cli_patch["merged_into_collab"], true);
    assert_eq!(cli_patch["applied_edits"], 1);

    // Confirm Surface A's live WS editor converges with Surface D's CLI patch!
    let ws_final = wait_for_ws_text(doc_a.as_ref(), |t| t.contains(d_insert)).await;
    assert!(ws_final.contains(a_insert));
    assert!(ws_final.contains(b_insert));
    assert!(ws_final.contains(c_insert));
    assert!(ws_final.contains(d_insert));

    // 3. `collab status` via CLI observes the active live WS session (`alice`).
    let cli_cstatus = cli.run_ok_json(&["collab", "status", note_rel]);
    assert_eq!(cli_cstatus["active"], true);
    assert!(cli_cstatus["editors_count"].as_u64().unwrap_or(0) >= 1);

    // 4. `lock list` via CLI observes `bob`'s active attachment lock from Surface B.
    let cli_locks = cli.run_ok_json(&["lock", "list"]);
    assert!(
        cli_locks["locks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["lock_id"] == att_lock_id && l["path"] == att_rel),
        "CLI lock list must observe Surface B's attachment lock: {cli_locks}"
    );

    // Admin force-releases `bob`'s lock over HTTP so `lock.force_released` is recorded in audit log.
    let force_rel = http
        .delete(format!("{lock_url}?force=true"))
        .bearer_auth(&alice_pat)
        .send()
        .await
        .expect("admin force release lock");
    assert_eq!(force_rel.status(), StatusCode::NO_CONTENT);

    // 5. `collab flush` via CLI materializes converged CRDT bytes atomically to disk!
    let cli_flush = cli.run_ok_json(&["collab", "flush", note_rel, "--capture-recovery"]);
    assert_eq!(cli_flush["path"], note_rel);
    assert!(
        cli_flush["recovery_version_id"].as_u64().is_some(),
        "flush --capture-recovery must record a recovery snapshot: {cli_flush}"
    );

    // 6. `admin audit list --json` via CLI observes vault-scoped AND server-wide security & admin events!
    let cli_audit_vault = cli.run_ok_json(&["admin", "audit", "list", "--limit", "50"]);
    let cli_vault_actions: Vec<&str> = cli_audit_vault["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["action"].as_str())
        .collect();
    for expected_action in ["admin.vault_grant.updated", "lock.force_released"] {
        assert!(
            cli_vault_actions.contains(&expected_action),
            "CLI vault-scoped audit log missing {expected_action}; actions={cli_vault_actions:?}"
        );
    }

    let cli_audit = cli.run_ok_json_server_only(&["admin", "audit", "list", "--limit", "50"]);
    let cli_audit_actions: Vec<&str> = cli_audit["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["action"].as_str())
        .collect();
    for expected_action in [
        "admin.user.created",
        "admin.vault_grant.updated",
        "lock.force_released",
    ] {
        assert!(
            cli_audit_actions.contains(&expected_action),
            "CLI server-wide audit log missing {expected_action}; actions={cli_audit_actions:?}"
        );
    }

    // 7. `rustidian-cli mcp serve --stdio` bridged to the exact same live server!
    let mut stdio_child = cli
        .cmd(&["mcp", "serve", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rustidian-cli mcp serve --stdio");
    let mut stdio_in = stdio_child.stdin.take().unwrap();
    let mut stdio_reader = BufReader::new(stdio_child.stdout.take().unwrap());

    // initialize
    writeln!(
        stdio_in,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "four-surface-stdio", "version": "1.0.0" }
            }
        })
    )
    .unwrap();
    stdio_in.flush().unwrap();
    let mut line = String::new();
    stdio_reader.read_line(&mut line).unwrap();
    let stdio_init: Value = serde_json::from_str(&line).expect("valid JSON-RPC initialize");
    assert_eq!(stdio_init["result"]["protocolVersion"], "2025-11-25");

    // notifications/initialized
    writeln!(
        stdio_in,
        "{}",
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    )
    .unwrap();
    stdio_in.flush().unwrap();

    // tools/list -> exact 120 tools
    writeln!(
        stdio_in,
        "{}",
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} })
    )
    .unwrap();
    stdio_in.flush().unwrap();
    line.clear();
    stdio_reader.read_line(&mut line).unwrap();
    let stdio_tools: Value = serde_json::from_str(&line).expect("valid JSON-RPC tools/list");
    assert_eq!(
        stdio_tools["result"]["tools"].as_array().unwrap().len(),
        120
    );

    // tools/call (`note_read`) -> reads converged note through stdio bridge
    writeln!(
        stdio_in,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "note_read",
                "arguments": { "vault_id": "demo", "path": note_rel }
            }
        })
    )
    .unwrap();
    stdio_in.flush().unwrap();
    line.clear();
    stdio_reader.read_line(&mut line).unwrap();
    let stdio_read: Value = serde_json::from_str(&line).expect("valid JSON-RPC note_read");
    assert_ne!(stdio_read["result"]["isError"], true);
    let cli_stdio_text = stdio_read["result"]["structuredContent"]["content"]
        .as_str()
        .expect("stdio note_read content")
        .to_owned();

    drop(stdio_in);
    let stdio_status = stdio_child.wait().expect("wait mcp serve --stdio");
    assert_eq!(stdio_status.code(), Some(0));

    // =========================================================================
    // Final Invariant Assertions across ALL 4 surfaces + on-disk vault
    // =========================================================================
    // 1. Read converged UTF-8 Markdown bytes from every surface + on-disk file!
    let disk_bytes = fs::read(vault_dir.join(note_rel)).expect("read on-disk note");
    let disk_text = String::from_utf8(disk_bytes.clone()).expect("valid UTF-8 on disk");

    // Surface A (live WS CRDT)
    let surface_a_text = doc_a.current_text();

    // Surface B (HTTP REST GET)
    let surface_b_json: Value = http
        .get(&note_url)
        .bearer_auth(&alice_pat)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let surface_b_text = surface_b_json["content"].as_str().unwrap().to_owned();

    // Surface C (MCP `note_read` AND `resources/read`)
    let surface_c_tool = owner_mcp
        .call_tool(
            8,
            "note_read",
            json!({ "vault_id": "demo", "path": note_rel }),
        )
        .await;
    let surface_c_tool_text = surface_c_tool.structured_content.as_ref().unwrap()["content"]
        .as_str()
        .unwrap()
        .to_owned();
    let surface_c_res = owner_mcp.read_resource(9, &res_uri).await;
    let surface_c_res_text = match &surface_c_res.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text.clone(),
        other => panic!("expected text resource, got {other:?}"),
    };

    // Surface D (`rustidian-cli note read --raw` AND `mcp serve --stdio`)
    let cli_raw_final = cli.run(&["note", "read", note_rel, "--raw"]);
    assert_eq!(cli_raw_final.status.code(), Some(0));

    let expected_converged = format!("{baseline_md}{a_insert}{b_insert}{c_insert}{d_insert}");
    assert_eq!(
        disk_text, expected_converged,
        "disk bytes match all 4 edits"
    );
    assert_eq!(
        surface_a_text.as_bytes(),
        disk_bytes.as_slice(),
        "Surface A (WS CRDT) must be bit-identical to on-disk file"
    );
    assert_eq!(
        surface_b_text.as_bytes(),
        disk_bytes.as_slice(),
        "Surface B (HTTP REST) must be bit-identical to on-disk file"
    );
    assert_eq!(
        surface_c_tool_text.as_bytes(),
        disk_bytes.as_slice(),
        "Surface C (MCP note_read) must be bit-identical to on-disk file"
    );
    assert_eq!(
        surface_c_res_text.as_bytes(),
        disk_bytes.as_slice(),
        "Surface C (MCP resource) must be bit-identical to on-disk file"
    );
    assert_eq!(
        cli_raw_final.stdout, disk_bytes,
        "Surface D (CLI note read --raw) must be bit-identical to on-disk file"
    );
    assert_eq!(
        cli_stdio_text.as_bytes(),
        disk_bytes.as_slice(),
        "Surface D (CLI mcp serve --stdio) must be bit-identical to on-disk file"
    );

    // Also verify attachment bytes on disk match `bob`'s lock-protected update.
    assert_eq!(fs::read(vault_dir.join(att_rel)).unwrap(), updated_bin);

    // Close WS doc cleanly before checking final vault tree and shutting down.
    doc_a.close();

    // 2. ZERO CRDT sidecar files exist anywhere inside `<temp-vault>/` or `<temp-vault>/.obsidian/`!
    let all_vault_paths = collect_all_paths(&vault_dir);
    for rel in &all_vault_paths {
        let s = rel.to_string_lossy();
        let file_name = rel
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        assert!(
            !file_name.ends_with(".collab")
                && !file_name.ends_with(".redb")
                && !file_name.ends_with(".wal")
                && !file_name.ends_with(".yrs")
                && !file_name.ends_with(".crdt")
                && !file_name.ends_with(".loro")
                && !s.contains(".collab"),
            "CRDT sidecar file leaked into vault: {s}"
        );
    }

    // 3. `<temp-vault>/.obsidian/` has ZERO modifications!
    let obsidian_after = snapshot_tree(&obsidian_dir);
    assert_eq!(
        obsidian_before, obsidian_after,
        ".obsidian/ directory must have ZERO modifications across all 4 surfaces"
    );

    // 4. Final HTTP `/v1/admin/audit-log` check confirms all key security & admin events!
    let http_audit_final: Value = http
        .get(format!("{}/v1/admin/audit-log?limit=50", handle.base_url))
        .bearer_auth(&alice_pat)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let final_actions: Vec<&str> = http_audit_final["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["action"].as_str())
        .collect();
    for expected_action in [
        "admin.user.created",
        "admin.vault_grant.updated",
        "lock.force_released",
    ] {
        assert!(
            final_actions.contains(&expected_action),
            "HTTP /v1/admin/audit-log missing {expected_action}; actions={final_actions:?}"
        );
    }

    handle.shutdown().await;
}
