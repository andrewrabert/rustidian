//! End-to-end MCP Streamable HTTP (`/mcp`) and local `stdio` (`rustidian-server --stdio`)
//! conformance test suite covering:
//! - Canonical 120-tool / 5-resource / 14-template / 5-prompt / 23-event catalog + `/v1/me/password` exclusion
//! - Protocol version negotiation (`2025-11-25`, `2025-06-18`, `2025-03-26` + structuredContent downgrade)
//! - Strict `Origin` DNS-rebinding defense even in `auth_mode = "none"`
//! - `Mcp-Session-Id` lifecycle, cross-caller `403`, and post-`DELETE` `404`
//! - Dynamic `tools/list` visibility (`93` none / `102` member / `120` owner) & RFC 9728 OAuth step-up
//! - End-to-end tool execution across all domains (vaults, notes, CAS, locks, patching, search,
//!   dataview, graph, note aids, recovery, vault state, collab/presence, profile, account, admin)
//! - `resources/list`, `resources/templates/list`, `resources/read`, `resources/subscribe` + live `GET /mcp` SSE + `Last-Event-ID` replay
//! - `prompts/list`, `prompts/get`, `completion/complete`
//! - Real child-process `rustidian-server --stdio --vault <path>` framing and EOF exit code `0`

use base64::Engine as _;
use futures_util::StreamExt;
use reqwest::StatusCode;
use rustidian_client::conformance::{copy_dir_recursive, demo_vault_source_dir};
use rustidian_protocol::{AuthMode, OAuthScope, ServerRole, VaultId, VaultPermission};
use rustidian_server::{
    ServerConfig,
    auth::ResourceKind,
    mcp::catalog::{ToolVisibility, catalog},
    spawn_test_server,
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    process::{Command, Stdio},
    time::Duration,
};
use tempfile::tempdir;

/// Parses a Streamable HTTP `POST /mcp` response body, handling both
/// `application/json` and `text/event-stream` (`data: <json-rpc>`) frames.
async fn parse_mcp_http_response(resp: reqwest::Response) -> Value {
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let text = resp.text().await.expect("read MCP HTTP response text");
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

struct McpHttpClient {
    http: reqwest::Client,
    url: String,
    session_id: Option<String>,
    protocol_version: String,
    bearer: Option<String>,
}

impl McpHttpClient {
    fn new(base_url: &str, protocol_version: &str, bearer: Option<String>) -> Self {
        Self {
            http: reqwest::Client::new(),
            url: format!("{base_url}/mcp"),
            session_id: None,
            protocol_version: protocol_version.to_owned(),
            bearer,
        }
    }

    async fn initialize(&mut self) -> Value {
        let mut req = self
            .http
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": self.protocol_version,
                    "capabilities": {},
                    "clientInfo": { "name": "mcp-conformance-test", "version": "1.0.0" }
                }
            }));
        if let Some(ref tok) = self.bearer {
            req = req.bearer_auth(tok);
        }
        let resp = req.send().await.expect("initialize POST /mcp");
        assert_eq!(resp.status(), StatusCode::OK);
        let sid = resp
            .headers()
            .get("mcp-session-id")
            .expect("Mcp-Session-Id header")
            .to_str()
            .unwrap()
            .to_owned();
        assert!(sid.len() >= 24, "Mcp-Session-Id must have 128+ bits");
        assert!(
            sid.bytes().all(|b| (0x21..=0x7E).contains(&b)),
            "Mcp-Session-Id must be printable ASCII 0x21..=0x7E"
        );
        self.session_id = Some(sid);
        let body = parse_mcp_http_response(resp).await;
        assert_eq!(
            body["result"]["protocolVersion"].as_str().unwrap(),
            self.protocol_version
        );

        // Send `notifications/initialized` -> 202 Accepted.
        let mut nreq = self
            .http
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", &self.protocol_version)
            .header("Mcp-Session-Id", self.session_id.as_deref().unwrap())
            .json(&json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized"
            }));
        if let Some(ref tok) = self.bearer {
            nreq = nreq.bearer_auth(tok);
        }
        let nresp = nreq.send().await.unwrap();
        assert_eq!(nresp.status(), StatusCode::ACCEPTED);
        body
    }

    async fn rpc_raw(&self, id: u64, method: &str, params: Value) -> reqwest::Response {
        let mut req = self
            .http
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", &self.protocol_version)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params,
            }));
        if let Some(ref sid) = self.session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        if let Some(ref tok) = self.bearer {
            req = req.bearer_auth(tok);
        }
        req.send().await.expect("POST /mcp")
    }

    async fn rpc(&self, id: u64, method: &str, params: Value) -> Value {
        let resp = self.rpc_raw(id, method, params).await;
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "method {method} failed with status {}",
            resp.status()
        );
        parse_mcp_http_response(resp).await
    }

    async fn call_tool(&self, id: u64, name: &str, arguments: Value) -> Value {
        let body = self
            .rpc(
                id,
                "tools/call",
                json!({ "name": name, "arguments": arguments }),
            )
            .await;
        assert!(
            body.get("error").is_none(),
            "unexpected JSON-RPC error for tool {name}: {body}"
        );
        body["result"].clone()
    }
}

#[test]
fn mcp_catalog_and_security_invariants() {
    let cat = catalog();
    assert_eq!(cat.tools.len(), 120);
    assert_eq!(
        cat.tools
            .iter()
            .filter(|t| t.visibility == ToolVisibility::Always)
            .count(),
        93
    );
    assert_eq!(
        cat.tools
            .iter()
            .filter(|t| t.visibility == ToolVisibility::AuthEnabledOnly)
            .count(),
        9
    );
    assert_eq!(
        cat.tools
            .iter()
            .filter(|t| t.visibility == ToolVisibility::AuthAndAdminOnly)
            .count(),
        18
    );
    assert_eq!(cat.static_resources.len(), 5);
    assert_eq!(cat.resource_templates.len(), 14);
    assert_eq!(cat.prompts.len(), 5);
    assert_eq!(cat.event_mappings.len(), 23);

    for t in &cat.tools {
        assert!(
            t.http_mapping.path.starts_with("/v1/"),
            "tool {} must map to /v1/*",
            t.name
        );
        assert_ne!(
            t.http_mapping.path, "/v1/me/password",
            "POST /v1/me/password must never be exposed as an MCP tool"
        );
    }
}

#[tokio::test]
async fn mcp_streamable_http_lifecycle_versions_origin_and_session() {
    let tmp = tempdir().unwrap();
    let vault_dir = tmp.path().join("demo");
    copy_dir_recursive(&demo_vault_source_dir(), &vault_dir).unwrap();

    let mut cfg = ServerConfig::loopback(tmp.path().join("state"));
    cfg.listen_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.initial_vaults.push(("demo".into(), vault_dir));

    let handle = spawn_test_server(cfg).await.unwrap();
    let http = reqwest::Client::new();
    let mcp_url = format!("{}/mcp", handle.base_url);

    // 1. Strict Origin DNS-rebinding check EVEN in auth_mode=none!
    for method in [
        reqwest::Method::POST,
        reqwest::Method::GET,
        reqwest::Method::DELETE,
    ] {
        let resp = http
            .request(method.clone(), &mcp_url)
            .header("Origin", "https://evil.attacker.example")
            .header("Accept", "application/json, text/event-stream")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "disallowed Origin must be rejected with 403 on {method} /mcp"
        );
    }

    // 2. Initialize all 3 supported protocol versions and verify 2025-03-26 omits structuredContent.
    for ver in ["2025-11-25", "2025-06-18", "2025-03-26"] {
        let mut client = McpHttpClient::new(&handle.base_url, ver, None);
        let init = client.initialize().await;
        assert_eq!(init["result"]["capabilities"]["tools"]["listChanged"], true);
        assert_eq!(
            init["result"]["capabilities"]["resources"]["subscribe"],
            true
        );
        assert_eq!(
            init["result"]["capabilities"]["prompts"]["listChanged"],
            true
        );

        let ping = client.rpc(2, "ping", json!({})).await;
        assert_eq!(ping["result"], json!({}));

        let lvl = client
            .rpc(3, "logging/setLevel", json!({ "level": "debug" }))
            .await;
        assert_eq!(lvl["result"], json!({}));

        let caps = client.call_tool(4, "server_capabilities", json!({})).await;
        assert_eq!(caps["isError"], false);
        assert!(caps["content"][0]["text"].is_string());
        if ver == "2025-03-26" {
            assert!(
                caps.get("structuredContent").is_none(),
                "2025-03-26 must omit structuredContent"
            );
        } else {
            assert!(
                caps["structuredContent"].is_object(),
                "{ver} must include structuredContent"
            );
            assert_eq!(caps["structuredContent"]["auth_mode"], "none");
        }

        // Unsupported MCP-Protocol-Version header -> 400 Bad Request.
        let bad_ver = http
            .post(&mcp_url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "1999-01-01")
            .header("Mcp-Session-Id", client.session_id.as_deref().unwrap())
            .json(&json!({ "jsonrpc": "2.0", "id": 5, "method": "ping" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_ver.status(), StatusCode::BAD_REQUEST);

        // DELETE /mcp terminates session -> 204; subsequent POST returns 404!
        let del = http
            .delete(&mcp_url)
            .header("MCP-Protocol-Version", ver)
            .header("Mcp-Session-Id", client.session_id.as_deref().unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(del.status(), StatusCode::NO_CONTENT);

        let after_del = client.rpc_raw(6, "ping", json!({})).await;
        assert_eq!(after_del.status(), StatusCode::NOT_FOUND);
    }

    handle.shutdown().await;
}

#[tokio::test]
async fn mcp_dynamic_tool_visibility_oauth_step_up_and_session_binding() {
    let tmp = tempdir().unwrap();
    let vault_none = tmp.path().join("demo-none");
    let vault_auth = tmp.path().join("demo-auth");
    copy_dir_recursive(&demo_vault_source_dir(), &vault_none).unwrap();
    copy_dir_recursive(&demo_vault_source_dir(), &vault_auth).unwrap();

    // Part A: auth_mode=none exposes exactly 93 tools (hiding 9 account + 18 admin).
    let mut cfg_none = ServerConfig::loopback(tmp.path().join("state-none"));
    cfg_none.listen_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg_none.initial_vaults.push(("demo".into(), vault_none));
    let h_none = spawn_test_server(cfg_none).await.unwrap();
    let mut none_client = McpHttpClient::new(&h_none.base_url, "2025-11-25", None);
    none_client.initialize().await;
    let none_tools = none_client.rpc(2, "tools/list", json!({})).await;
    let none_list = none_tools["result"]["tools"].as_array().unwrap();
    assert_eq!(none_list.len(), 93, "auth_mode=none must expose 93 tools");
    assert!(
        none_list
            .iter()
            .all(|t| !t["name"].as_str().unwrap().starts_with("admin_")
                && !t["name"].as_str().unwrap().starts_with("account_"))
    );
    h_none.shutdown().await;

    // Part B: auth_mode=oauth2-embedded with owner (120) vs member (102) + step-up + aud=/mcp JWT.
    let pat_file = tmp.path().join("owner.pat");
    let mut cfg_auth = ServerConfig::loopback(tmp.path().join("state-auth"));
    cfg_auth.listen_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg_auth.auth_mode = AuthMode::OAuth2Embedded;
    cfg_auth.initial_vaults.push(("demo".into(), vault_auth));
    cfg_auth.bootstrap_owner = Some(("owner".into(), "OwnerPass123!".into()));
    cfg_auth.bootstrap_owner_pat_file = Some(pat_file.clone());
    let h_auth = spawn_test_server(cfg_auth).await.unwrap();

    let owner_pat = std::fs::read_to_string(&pat_file)
        .unwrap()
        .trim()
        .to_owned();

    // 1. Unauthenticated POST /mcp returns 401 with RFC 9728 WWW-Authenticate for /mcp.
    let unauth = reqwest::Client::new()
        .post(format!("{}/mcp", h_auth.base_url))
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-11-25" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    let www = unauth
        .headers()
        .get("www-authenticate")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        www.contains("/.well-known/oauth-protected-resource/mcp"),
        "expected MCP resource_metadata in WWW-Authenticate, got: {www}"
    );

    // 2. Owner sees all 120 tools (93 always + 9 account + 18 admin).
    let mut owner_mcp = McpHttpClient::new(&h_auth.base_url, "2025-11-25", Some(owner_pat.clone()));
    owner_mcp.initialize().await;
    let owner_tools = owner_mcp.rpc(2, "tools/list", json!({})).await;
    assert_eq!(
        owner_tools["result"]["tools"].as_array().unwrap().len(),
        120,
        "owner with full scopes must see all 120 tools"
    );

    // 3. Create a member via MCP `admin_user_create` and grant vault read via `admin_vault_grant_set`.
    let created_user = owner_mcp
        .call_tool(
            3,
            "admin_user_create",
            json!({
                "username": "alice",
                "display_name": "Alice Member",
                "role": "member",
                "password": "AlicePassword123!"
            }),
        )
        .await;
    assert_eq!(created_user["isError"], false);
    let alice_id = created_user["structuredContent"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let grant_res = owner_mcp
        .call_tool(
            4,
            "admin_vault_grant_set",
            json!({
                "user_id": alice_id,
                "vault_id": "demo",
                "permission": "write"
            }),
        )
        .await;
    assert_eq!(grant_res["isError"], false);

    // Verify account_* tools work for owner too.
    let me_res = owner_mcp.call_tool(5, "account_me_get", json!({})).await;
    assert_eq!(me_res["isError"], false);
    assert_eq!(me_res["structuredContent"]["username"], "owner");

    // 4. Issue an OAuth 2.1 JWT for Alice specifically bound to RFC 8707 `aud = <base>/mcp`
    //    with read-only scopes (vaults:read, notes:read, profile:read).
    let mcp_resource = ResourceKind::Mcp.resource_uri(&h_auth.base_url);
    let (alice_mcp_jwt, _) = h_auth
        .state
        .auth
        .issue_access_token(
            &rustidian_protocol::UserId::new(alice_id.clone()),
            &[
                OAuthScope::VaultsRead,
                OAuthScope::NotesRead,
                OAuthScope::ProfileRead,
            ],
            &mcp_resource,
            None,
            Some("claude-connector"),
        )
        .unwrap();

    // 5. Alice sees 102 tools (93 always + 9 account, ZERO admin_*).
    let mut alice_mcp =
        McpHttpClient::new(&h_auth.base_url, "2025-11-25", Some(alice_mcp_jwt.clone()));
    alice_mcp.initialize().await;
    let alice_tools = alice_mcp.rpc(2, "tools/list", json!({})).await;
    let alice_list = alice_tools["result"]["tools"].as_array().unwrap();
    assert_eq!(
        alice_list.len(),
        102,
        "authenticated member must see exactly 102 tools (93 + 9 account)"
    );
    assert!(
        alice_list
            .iter()
            .all(|t| !t["name"].as_str().unwrap().starts_with("admin_"))
    );

    // 6. Calling `vault_list` with Alice's `aud=/mcp` JWT succeeds cleanly via internal dispatch!
    let alice_vaults = alice_mcp.call_tool(3, "vault_list", json!({})).await;
    assert_eq!(alice_vaults["isError"], false);
    assert_eq!(alice_vaults["structuredContent"]["vaults"][0]["id"], "demo");

    // 7. Calling `note_write` with Alice's read-only token triggers HTTP 403 step-up challenge!
    let step_up = alice_mcp
        .rpc_raw(
            4,
            "tools/call",
            json!({
                "name": "note_write",
                "arguments": {
                    "vault_id": "demo",
                    "path": "StepUp.md",
                    "content": "# Blocked\n"
                }
            }),
        )
        .await;
    assert_eq!(step_up.status(), StatusCode::FORBIDDEN);
    let step_www = step_up
        .headers()
        .get("www-authenticate")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(step_www.contains(r#"error="insufficient_scope""#));
    assert!(step_www.contains("notes:write"));
    assert!(step_www.contains("/.well-known/oauth-protected-resource/mcp"));

    // 8. Cross-caller Mcp-Session-Id hijacking returns 403 Forbidden!
    let hijack = reqwest::Client::new()
        .post(format!("{}/mcp", h_auth.base_url))
        .bearer_auth(&alice_mcp_jwt)
        .header("MCP-Protocol-Version", "2025-11-25")
        .header("Mcp-Session-Id", owner_mcp.session_id.as_deref().unwrap())
        .json(&json!({ "jsonrpc": "2.0", "id": 9, "method": "ping" }))
        .send()
        .await
        .unwrap();
    assert_eq!(hijack.status(), StatusCode::FORBIDDEN);

    // Silence unused imports when checking role/vault permission types.
    let _ = (
        ServerRole::Member,
        VaultId::new("demo"),
        VaultPermission::Read,
    );

    h_auth.shutdown().await;
}

#[tokio::test]
async fn mcp_end_to_end_tools_across_all_domains() {
    let tmp = tempdir().unwrap();
    let vault_dir = tmp.path().join("demo");
    copy_dir_recursive(&demo_vault_source_dir(), &vault_dir).unwrap();

    let mut cfg = ServerConfig::loopback(tmp.path().join("state"));
    cfg.listen_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.initial_vaults.push(("demo".into(), vault_dir));
    let handle = spawn_test_server(cfg).await.unwrap();

    let mut mcp = McpHttpClient::new(&handle.base_url, "2025-11-25", None);
    mcp.initialize().await;

    // Vaults
    let vaults = mcp.call_tool(10, "vault_list", json!({})).await;
    assert_eq!(vaults["isError"], false);
    assert_eq!(vaults["structuredContent"]["vaults"][0]["id"], "demo");

    let tree = mcp
        .call_tool(11, "vault_tree", json!({ "vault_id": "demo" }))
        .await;
    assert_eq!(tree["isError"], false);
    assert!(
        !tree["structuredContent"]["notes"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Notes: create, read (bytes + lines), CAS mismatch recovery, lock + patch!
    let created = mcp
        .call_tool(
            12,
            "note_create",
            json!({
                "vault_id": "demo",
                "path": "MCP/SpecNote.md",
                "content": "---\nstatus: draft\n---\n# Title\nLine two\nLine three\n"
            }),
        )
        .await;
    assert_eq!(created["isError"], false);
    let rev1 = created["structuredContent"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();

    // Line-sliced note_read
    let read_lines = mcp
        .call_tool(
            13,
            "note_read",
            json!({
                "vault_id": "demo",
                "path": "MCP/SpecNote.md",
                "offset": 3,
                "limit": 2,
                "unit": "lines"
            }),
        )
        .await;
    assert_eq!(read_lines["isError"], false);
    assert_eq!(
        read_lines["structuredContent"]["content"],
        "# Title\nLine two\n"
    );
    assert_eq!(read_lines["structuredContent"]["has_more"], true);

    // CAS mismatch returns HTTP 200 with isError=true and structured revision_mismatch!
    let stale_write = mcp
        .call_tool(
            14,
            "note_write",
            json!({
                "vault_id": "demo",
                "path": "MCP/SpecNote.md",
                "content": "stale overwrite attempt",
                "expected_revision": "rev_stale_0000"
            }),
        )
        .await;
    assert_eq!(stale_write["isError"], true);
    assert_eq!(
        stale_write["structuredContent"]["code"],
        "revision_mismatch"
    );
    let current_rev = stale_write["structuredContent"]["current_revision"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(current_rev, rev1);

    // Acquire advisory lock, verify write without lock_id fails (isError: true, locked), then patch WITH lock_id!
    let lock_res = mcp
        .call_tool(
            15,
            "lock_acquire",
            json!({
                "vault_id": "demo",
                "path": "MCP/SpecNote.md",
                "reason": "MCP atomic edit"
            }),
        )
        .await;
    assert_eq!(lock_res["isError"], false);
    let lock_id = lock_res["structuredContent"]["lock_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let locked_err = mcp
        .call_tool(
            16,
            "note_write",
            json!({
                "vault_id": "demo",
                "path": "MCP/SpecNote.md",
                "content": "blocked by lock",
                "expected_revision": rev1
            }),
        )
        .await;
    assert_eq!(locked_err["isError"], true);
    assert_eq!(locked_err["structuredContent"]["code"], "locked");

    let patched = mcp
        .call_tool(
            17,
            "note_patch",
            json!({
                "vault_id": "demo",
                "path": "MCP/SpecNote.md",
                "base_revision": rev1,
                "three_way_text": "---\nstatus: draft\n---\n# Title\nLine two updated\nLine three\n",
                "lock_id": lock_id
            }),
        )
        .await;
    assert_eq!(patched["isError"], false);
    let rev2 = patched["structuredContent"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(rev2, rev1);

    let released = mcp
        .call_tool(
            18,
            "lock_release",
            json!({
                "vault_id": "demo",
                "path": "MCP/SpecNote.md",
                "lock_id": lock_id
            }),
        )
        .await;
    assert_eq!(released["isError"], false);
    assert_eq!(released["structuredContent"]["released"], true);

    // Colon custom methods on nested path (`%2F` encoding!): outline, properties set/get/remove!
    let outline = mcp
        .call_tool(
            19,
            "note_outline",
            json!({ "vault_id": "demo", "path": "MCP/SpecNote.md" }),
        )
        .await;
    assert_eq!(outline["isError"], false);
    assert_eq!(
        outline["structuredContent"]["headings"][0]["title"],
        "Title"
    );

    let prop_set = mcp
        .call_tool(
            20,
            "note_property_set",
            json!({
                "vault_id": "demo",
                "path": "MCP/SpecNote.md",
                "key": "status",
                "value": "published"
            }),
        )
        .await;
    assert_eq!(prop_set["isError"], false);
    assert_eq!(
        prop_set["structuredContent"]["properties"]["status"],
        "published"
    );

    // Attachments: write base64 + read inline + read resource_link
    let png_bytes = b"\x89PNG\r\n\x1a\nfake-png-data";
    let b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes);
    let att_write = mcp
        .call_tool(
            21,
            "attachment_write",
            json!({
                "vault_id": "demo",
                "path": "assets/sample.png",
                "data_base64": b64,
                "mime_type": "image/png"
            }),
        )
        .await;
    assert_eq!(att_write["isError"], false);

    let att_inline = mcp
        .call_tool(
            22,
            "attachment_read",
            json!({
                "vault_id": "demo",
                "path": "assets/sample.png",
                "inline_mode": "inline"
            }),
        )
        .await;
    assert_eq!(att_inline["isError"], false);
    assert_eq!(att_inline["structuredContent"]["data_base64"], b64);

    let att_link = mcp
        .call_tool(
            23,
            "attachment_read",
            json!({
                "vault_id": "demo",
                "path": "assets/sample.png",
                "inline_mode": "link_only"
            }),
        )
        .await;
    assert_eq!(att_link["isError"], false);
    assert_eq!(att_link["content"][1]["type"], "resource_link");
    assert_eq!(
        att_link["content"][1]["uri"],
        "rustidian://vault/demo/attachment/assets/sample.png"
    );

    // Search, Query, Dataview, Graph
    let sq = mcp
        .call_tool(
            24,
            "search_query",
            json!({ "vault_id": "demo", "query": "Line two updated" }),
        )
        .await;
    assert_eq!(sq["isError"], false);
    assert!(sq["structuredContent"]["total_matches"].as_u64().unwrap() >= 1);

    let dv = mcp
        .call_tool(
            25,
            "dataview_evaluate",
            json!({
                "vault_id": "demo",
                "query": "TABLE status FROM \"MCP\""
            }),
        )
        .await;
    assert_eq!(dv["isError"], false);
    assert_eq!(dv["structuredContent"]["status"], "table");

    let graph = mcp
        .call_tool(26, "graph_global", json!({ "vault_id": "demo" }))
        .await;
    assert_eq!(graph["isError"], false);
    assert!(graph["structuredContent"]["nodes"].is_array());

    // Note Aids: daily + random
    let daily = mcp
        .call_tool(
            27,
            "daily_note_open_or_create",
            json!({ "vault_id": "demo", "date": "2026-04-15" }),
        )
        .await;
    assert_eq!(daily["isError"], false);

    let rand_pick = mcp
        .call_tool(28, "random_note_pick", json!({ "vault_id": "demo" }))
        .await;
    assert_eq!(rand_pick["isError"], false);
    assert!(rand_pick["structuredContent"]["path"].is_string());

    // Vault state: bookmarks, presence, collab status
    let bm = mcp
        .call_tool(
            29,
            "bookmark_add",
            json!({ "vault_id": "demo", "path": "MCP/SpecNote.md", "title": "Spec" }),
        )
        .await;
    assert_eq!(bm["isError"], false);

    let pres = mcp
        .call_tool(
            30,
            "presence_set",
            json!({
                "vault_id": "demo",
                "path": "MCP/SpecNote.md",
                "activity": "Reviewing"
            }),
        )
        .await;
    assert_eq!(pres["isError"], false);

    let collab_st = mcp
        .call_tool(
            31,
            "collab_note_status",
            json!({ "vault_id": "demo", "path": "MCP/SpecNote.md" }),
        )
        .await;
    assert_eq!(collab_st["isError"], false);

    // Profile: preferences, home note, frecency
    let pref = mcp
        .call_tool(
            32,
            "profile_preferences_update",
            json!({ "preferences": { "appearance": "dark" } }),
        )
        .await;
    assert_eq!(pref["isError"], false);
    assert_eq!(
        pref["structuredContent"]["preferences"]["appearance"],
        "dark"
    );

    let home = mcp
        .call_tool(
            33,
            "home_note_set",
            json!({ "vault_id": "demo", "note_path": "MCP/SpecNote.md" }),
        )
        .await;
    assert_eq!(home["isError"], false);
    assert_eq!(
        home["structuredContent"]["target"]["path"],
        "MCP/SpecNote.md"
    );

    let frec = mcp
        .call_tool(
            34,
            "frecency_record",
            json!({ "vault_id": "demo", "path": "MCP/SpecNote.md" }),
        )
        .await;
    assert_eq!(frec["isError"], false);

    // Recovery: overwrite note once to trigger snapshot, then inspect recovery versions
    let _ = mcp
        .call_tool(
            35,
            "note_write",
            json!({
                "vault_id": "demo",
                "path": "MCP/SpecNote.md",
                "content": "# Overwritten\n",
                "on_conflict": "overwrite"
            }),
        )
        .await;
    let rec_files = mcp
        .call_tool(36, "recovery_files_list", json!({ "vault_id": "demo" }))
        .await;
    assert_eq!(rec_files["isError"], false);

    // Entries: trash & restore
    let trashed = mcp
        .call_tool(
            37,
            "entry_trash",
            json!({ "vault_id": "demo", "paths": ["MCP/SpecNote.md"] }),
        )
        .await;
    assert_eq!(trashed["isError"], false);
    let trash_id = trashed["structuredContent"]["trash_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let restored = mcp
        .call_tool(
            38,
            "trash_restore",
            json!({ "vault_id": "demo", "trash_id": trash_id }),
        )
        .await;
    assert_eq!(restored["isError"], false);

    handle.shutdown().await;
}

#[tokio::test]
async fn mcp_resources_subscriptions_sse_prompts_and_completions() {
    let tmp = tempdir().unwrap();
    let vault_dir = tmp.path().join("demo");
    copy_dir_recursive(&demo_vault_source_dir(), &vault_dir).unwrap();

    let mut cfg = ServerConfig::loopback(tmp.path().join("state"));
    cfg.listen_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.initial_vaults.push(("demo".into(), vault_dir));
    let handle = spawn_test_server(cfg).await.unwrap();

    let mut mcp = McpHttpClient::new(&handle.base_url, "2025-11-25", None);
    mcp.initialize().await;

    // 1. resources/list & resources/templates/list
    let rlist = mcp.rpc(1, "resources/list", json!({})).await;
    // In auth_mode=none, `rustidian://account/me` is hidden -> 4 static resources visible.
    assert_eq!(rlist["result"]["resources"].as_array().unwrap().len(), 4);

    let tlist = mcp.rpc(2, "resources/templates/list", json!({})).await;
    assert_eq!(
        tlist["result"]["resourceTemplates"]
            .as_array()
            .unwrap()
            .len(),
        14
    );

    // 2. resources/read (static + templated)
    let caps = mcp
        .rpc(
            3,
            "resources/read",
            json!({ "uri": "rustidian://server/capabilities" }),
        )
        .await;
    assert_eq!(
        caps["result"]["contents"][0]["mimeType"],
        "application/json"
    );

    let note_create = mcp
        .call_tool(
            4,
            "note_create",
            json!({
                "vault_id": "demo",
                "path": "SubTarget.md",
                "content": "# Initial\nHello MCP resources!\n"
            }),
        )
        .await;
    assert_eq!(note_create["isError"], false);

    let note_res = mcp
        .rpc(
            5,
            "resources/read",
            json!({ "uri": "rustidian://vault/demo/note/SubTarget.md" }),
        )
        .await;
    assert_eq!(
        note_res["result"]["contents"][0]["mimeType"],
        "text/markdown"
    );
    assert_eq!(
        note_res["result"]["contents"][0]["text"],
        "# Initial\nHello MCP resources!\n"
    );
    assert!(note_res["result"]["contents"][0]["_meta"]["revision"].is_string());

    // 3. resources/subscribe + live GET /mcp SSE notification when note updates!
    let target_uri = "rustidian://vault/demo/note/SubTarget.md";
    let sub = mcp
        .rpc(6, "resources/subscribe", json!({ "uri": target_uri }))
        .await;
    assert_eq!(sub["result"], json!({}));

    let sse_resp = reqwest::Client::new()
        .get(format!("{}/mcp", handle.base_url))
        .header("Accept", "text/event-stream")
        .header("MCP-Protocol-Version", "2025-11-25")
        .header("Mcp-Session-Id", mcp.session_id.as_deref().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut sse_stream = sse_resp.bytes_stream();

    // Mutate the subscribed note to trigger `note.upserted` -> `notifications/resources/updated`.
    let upd = mcp
        .call_tool(
            7,
            "note_write",
            json!({
                "vault_id": "demo",
                "path": "SubTarget.md",
                "content": "# Updated\nTriggered live SSE!\n",
                "on_conflict": "overwrite"
            }),
        )
        .await;
    assert_eq!(upd["isError"], false);

    // Read SSE chunks until we observe the `notifications/resources/updated` for `SubTarget.md`.
    let mut accumulated = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), sse_stream.next()).await {
            Ok(Some(Ok(chunk))) => {
                accumulated.push_str(&String::from_utf8_lossy(&chunk));
                if accumulated.contains("notifications/resources/updated")
                    && accumulated.contains(target_uri)
                {
                    break;
                }
            }
            _ => break,
        }
    }
    assert!(
        accumulated.contains("notifications/resources/updated") && accumulated.contains(target_uri),
        "expected live notifications/resources/updated for {target_uri} on GET /mcp, got: {accumulated}"
    );
    drop(sse_stream);

    // 4. Verify `Last-Event-ID: 0` replay on reconnect replays the buffered notification!
    let replay_resp = reqwest::Client::new()
        .get(format!("{}/mcp", handle.base_url))
        .header("Accept", "text/event-stream")
        .header("MCP-Protocol-Version", "2025-11-25")
        .header("Mcp-Session-Id", mcp.session_id.as_deref().unwrap())
        .header("Last-Event-ID", "0")
        .send()
        .await
        .unwrap();
    assert_eq!(replay_resp.status(), StatusCode::OK);
    let mut replay_stream = replay_resp.bytes_stream();
    let mut replay_buf = String::new();
    let replay_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < replay_deadline {
        match tokio::time::timeout(Duration::from_millis(500), replay_stream.next()).await {
            Ok(Some(Ok(chunk))) => {
                replay_buf.push_str(&String::from_utf8_lossy(&chunk));
                if replay_buf.contains("notifications/resources/updated")
                    && replay_buf.contains(target_uri)
                {
                    break;
                }
            }
            _ => break,
        }
    }
    assert!(
        replay_buf.contains("notifications/resources/updated") && replay_buf.contains(target_uri),
        "expected Last-Event-ID replay to include {target_uri}, got: {replay_buf}"
    );
    drop(replay_stream);

    // 5. prompts/list & prompts/get (all 5 prompts)
    let plist = mcp.rpc(8, "prompts/list", json!({})).await;
    assert_eq!(plist["result"]["prompts"].as_array().unwrap().len(), 5);

    for (pid, pname, args) in [
        (9, "daily_briefing", json!({ "vault_id": "demo" })),
        (
            10,
            "synthesize_topic",
            json!({ "vault_id": "demo", "topic": "Rustidian" }),
        ),
        (11, "audit_backlinks", json!({ "vault_id": "demo" })),
        (12, "apply_template", json!({ "vault_id": "demo" })),
        (
            13,
            "dataview_query_helper",
            json!({ "vault_id": "demo", "goal": "List all notes" }),
        ),
    ] {
        let pres = mcp
            .rpc(
                pid,
                "prompts/get",
                json!({ "name": pname, "arguments": args }),
            )
            .await;
        let msgs = pres["result"]["messages"].as_array().unwrap();
        assert!(!msgs.is_empty(), "prompt {pname} must return messages");
        assert!(
            msgs[0]["content"]["text"]
                .as_str()
                .unwrap()
                .contains("demo"),
            "prompt {pname} must substitute vault_id"
        );
    }

    // 6. completion/complete for `vault_id` and `path`
    let comp_vault = mcp
        .rpc(
            14,
            "completion/complete",
            json!({
                "ref": { "type": "ref/resource", "uri": "rustidian://vault/{vault_id}/tree" },
                "argument": { "name": "vault_id", "value": "de" }
            }),
        )
        .await;
    let vals = comp_vault["result"]["completion"]["values"]
        .as_array()
        .unwrap();
    assert!(vals.iter().any(|v| v == "demo"));

    let comp_path = mcp
        .rpc(
            15,
            "completion/complete",
            json!({
                "ref": { "type": "ref/resource", "uri": "rustidian://vault/demo/note/{+path}" },
                "argument": { "name": "path", "value": "Sub" }
            }),
        )
        .await;
    let pvals = comp_path["result"]["completion"]["values"]
        .as_array()
        .unwrap();
    assert!(pvals.iter().any(|v| v == "SubTarget.md"));

    handle.shutdown().await;
}

#[test]
fn mcp_stdio_child_process_end_to_end() {
    let tmp = tempdir().unwrap();
    let vault_dir = tmp.path().join("demo");
    let state_dir = tmp.path().join("stdio-state");
    copy_dir_recursive(&demo_vault_source_dir(), &vault_dir).unwrap();

    let bin = env!("CARGO_BIN_EXE_rustidian-server");
    let mut child = Command::new(bin)
        .arg("--stdio")
        .arg("--vault")
        .arg(format!("demo={}", vault_dir.display()))
        .arg("--state-dir")
        .arg(&state_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rustidian-server --stdio");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut stdout_reader = BufReader::new(stdout);

    fn send_and_recv(
        stdin: &mut std::process::ChildStdin,
        stdout_reader: &mut BufReader<std::process::ChildStdout>,
        payload: &Value,
    ) -> Value {
        let expected_id = payload.get("id").cloned();
        let mut s = serde_json::to_string(payload).unwrap();
        s.push('\n');
        stdin.write_all(s.as_bytes()).unwrap();
        stdin.flush().unwrap();
        loop {
            let mut raw = String::new();
            let n = stdout_reader.read_line(&mut raw).expect("read stdout line");
            assert!(n > 0, "unexpected EOF on stdio stdout");
            assert!(raw.ends_with('\n'), "stdio frame must be newline-delimited");
            let frame: Value = serde_json::from_str(raw.trim())
                .expect("every stdout line must be valid JSON-RPC 2.0");
            assert_eq!(frame["jsonrpc"], "2.0");
            if frame.get("id").is_none() {
                // Valid server-initiated MCP notification (e.g. notifications/resources/list_changed).
                assert!(frame["method"].is_string());
                continue;
            }
            assert_eq!(frame.get("id").cloned(), expected_id);
            return frame;
        }
    }

    // 1. initialize
    let init_resp = send_and_recv(
        &mut stdin,
        &mut stdout_reader,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "stdio-test", "version": "1.0" }
            }
        }),
    );
    assert_eq!(init_resp["jsonrpc"], "2.0");
    assert_eq!(init_resp["id"], 1);
    assert_eq!(init_resp["result"]["protocolVersion"], "2025-11-25");

    // 2. notifications/initialized (produces zero output on stdout)
    stdin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .unwrap();
    stdin.flush().unwrap();

    // 3. tools/list -> 93 tools (auth_mode=none)
    let list_resp = send_and_recv(
        &mut stdin,
        &mut stdout_reader,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
    );
    assert_eq!(list_resp["id"], 2);
    assert_eq!(list_resp["result"]["tools"].as_array().unwrap().len(), 93);

    // 4. note_create -> note_read -> note_patch
    let create_resp = send_and_recv(
        &mut stdin,
        &mut stdout_reader,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "note_create",
                "arguments": {
                    "vault_id": "demo",
                    "path": "StdioNote.md",
                    "content": "# Hello Stdio\nInitial body.\n"
                }
            }
        }),
    );
    assert_eq!(create_resp["result"]["isError"], false);
    let rev = create_resp["result"]["structuredContent"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();

    let read_resp = send_and_recv(
        &mut stdin,
        &mut stdout_reader,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "note_read",
                "arguments": {
                    "vault_id": "demo",
                    "path": "StdioNote.md"
                }
            }
        }),
    );
    assert_eq!(read_resp["result"]["isError"], false);
    assert_eq!(
        read_resp["result"]["structuredContent"]["content"],
        "# Hello Stdio\nInitial body.\n"
    );

    let patch_resp = send_and_recv(
        &mut stdin,
        &mut stdout_reader,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "note_patch",
                "arguments": {
                    "vault_id": "demo",
                    "path": "StdioNote.md",
                    "base_revision": rev,
                    "three_way_text": "# Hello Stdio\nPatched via stdio!\n"
                }
            }
        }),
    );
    assert_eq!(patch_resp["result"]["isError"], false);

    // 5. Close stdin (EOF) -> child exits cleanly with code 0!
    drop(stdin);
    let status = child.wait().expect("wait on stdio child");
    assert!(
        status.success(),
        "rustidian-server --stdio must exit with code 0 on EOF, got {status}"
    );

    // Verify bytes persisted atomically on disk!
    let disk = std::fs::read_to_string(vault_dir.join("StdioNote.md")).unwrap();
    assert_eq!(disk, "# Hello Stdio\nPatched via stdio!\n");
}
