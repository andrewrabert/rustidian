//! End-to-end OAuth 2.1 AS/RS, PKCE S256, DCR, Refresh Rotation & Reuse Family Revocation,
//! Personal Access Tokens, RBAC/Vault ACLs, Last-Owner Guard, AuthMode 501 semantics,
//! and Audit Log integration tests.

use reqwest::{StatusCode, redirect::Policy};
use rustidian_client::{
    ServerClient,
    conformance::{copy_dir_recursive, demo_vault_source_dir},
    credentials::{CredentialStore, MemoryCredentialStore, SecretString, StoredCredential},
    remote::{
        RemoteClient, RemoteClientConfig,
        http::{exchange_code, generate_pkce, refresh_oauth_token, register_dcr},
    },
    traits::UserListFilter,
};
use rustidian_protocol::{
    AdminCreateUserRequest, AdminUpdateUserRequest, AuditLogFilter, AuthMode, CreatePatRequest,
    DcrRequest, OAuthScope, ProblemCode, ProblemDetails, ServerId, ServerRole, VaultId,
    VaultPermission,
};
use rustidian_server::{ServerConfig, spawn_test_server};
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
};
use tempfile::tempdir;
use url::Url;

fn extract_hidden_input(html: &str, name: &str) -> Option<String> {
    let marker = format!(r#"name="{name}" value=""#);
    let start = html.find(&marker)? + marker.len();
    let end = html[start..].find('"')? + start;
    Some(html[start..end].to_owned())
}

#[tokio::test]
async fn oauth2_embedded_pkce_dcr_rotation_reuse_rbac_pat_and_audit() {
    let tmp = tempdir().unwrap();
    let vault_a = tmp.path().join("vault-a");
    let vault_b = tmp.path().join("vault-b");
    let state_dir = tmp.path().join("state");
    let pat_file = tmp.path().join("owner.pat");
    copy_dir_recursive(&demo_vault_source_dir(), &vault_a).unwrap();
    copy_dir_recursive(&demo_vault_source_dir(), &vault_b).unwrap();

    let mut cfg = ServerConfig::loopback(state_dir);
    cfg.listen_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.auth_mode = AuthMode::OAuth2Embedded;
    cfg.initial_vaults.push(("alpha".into(), vault_a));
    cfg.initial_vaults.push(("beta".into(), vault_b));
    cfg.bootstrap_owner = Some(("owner".into(), "SuperSecretPass123!".into()));
    cfg.bootstrap_owner_pat_file = Some(pat_file.clone());

    let handle = spawn_test_server(cfg).await.expect("spawn oauth2 server");
    let owner_pat = std::fs::read_to_string(&pat_file)
        .unwrap()
        .trim()
        .to_owned();
    assert!(owner_pat.starts_with("rstd_pat_"));

    let http = reqwest::Client::builder()
        .redirect(Policy::none())
        .build()
        .unwrap();

    // 1. Unauthenticated request returns 401 with RFC 9728 WWW-Authenticate header.
    let unauth = http
        .get(format!("{}/v1/vaults", handle.base_url))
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
    assert!(www.contains("resource_metadata="));
    assert!(www.contains("/.well-known/oauth-protected-resource"));

    // 2. Discovery metadata (RFC 9728 v1 + mcp, RFC 8414 AS, JWKS Ed25519).
    let prm_v1: serde_json::Value = http
        .get(format!(
            "{}/.well-known/oauth-protected-resource",
            handle.base_url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prm_v1["scopes_supported"].as_array().unwrap().len(), 12);

    let prm_mcp: serde_json::Value = http
        .get(format!(
            "{}/.well-known/oauth-protected-resource/mcp",
            handle.base_url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prm_mcp["scopes_supported"].as_array().unwrap().len(), 7);

    let asm: serde_json::Value = http
        .get(format!(
            "{}/.well-known/oauth-authorization-server",
            handle.base_url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        asm["code_challenge_methods_supported"],
        serde_json::json!(["S256"])
    );
    assert_eq!(asm["client_id_metadata_document_supported"], true);

    let jwks: serde_json::Value = http
        .get(format!("{}/.well-known/jwks.json", handle.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(jwks["keys"][0]["kty"], "OKP");
    assert_eq!(jwks["keys"][0]["crv"], "Ed25519");
    assert_eq!(jwks["keys"][0]["alg"], "EdDSA");

    // 3. DCR rejects non-loopback http:// redirect_uri and accepts loopback / https / rustidian://.
    let bad_dcr = http
        .post(format!("{}/oauth/register", handle.base_url))
        .json(&DcrRequest {
            client_name: Some("Bad Client".into()),
            redirect_uris: vec!["http://evil.example.com/cb".into()],
            grant_types: vec![],
            response_types: vec![],
            token_endpoint_auth_method: Some("none".into()),
            scope: None,
            client_uri: None,
            software_id: None,
            software_version: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(bad_dcr.status(), StatusCode::BAD_REQUEST);

    let dcr = register_dcr(
        &http,
        &format!("{}/oauth/register", handle.base_url),
        &DcrRequest {
            client_name: Some("Test Desktop".into()),
            redirect_uris: vec![
                "http://127.0.0.1:49999/callback".into(),
                "rustidian://oauth/callback".into(),
            ],
            grant_types: vec!["authorization_code".into(), "refresh_token".into()],
            response_types: vec!["code".into()],
            token_endpoint_auth_method: Some("none".into()),
            scope: None,
            client_uri: None,
            software_id: None,
            software_version: None,
        },
    )
    .await
    .expect("DCR registration succeeds");

    // 4. PKCE `plain` is strictly rejected; `S256` works end-to-end with security headers.
    let pkce = generate_pkce();
    let plain_resp = http
        .get(format!("{}/oauth/authorize", handle.base_url))
        .query(&[
            ("response_type", "code"),
            ("client_id", dcr.client_id.as_str()),
            ("redirect_uri", "http://127.0.0.1:49999/callback"),
            ("scope", "vaults:read notes:read offline_access"),
            ("state", pkce.state.as_str()),
            ("code_challenge", pkce.challenge.as_str()),
            ("code_challenge_method", "plain"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(plain_resp.status(), StatusCode::BAD_REQUEST);

    let resource_v1 = format!("{}/v1", handle.base_url);
    let auth_get = http
        .get(format!("{}/oauth/authorize", handle.base_url))
        .query(&[
            ("response_type", "code"),
            ("client_id", dcr.client_id.as_str()),
            ("redirect_uri", "http://127.0.0.1:49999/callback"),
            (
                "scope",
                "vaults:read notes:read profile:read offline_access",
            ),
            ("state", pkce.state.as_str()),
            ("code_challenge", pkce.challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("resource", resource_v1.as_str()),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(auth_get.status(), StatusCode::OK);
    assert_eq!(auth_get.headers().get("x-frame-options").unwrap(), "DENY");
    assert_eq!(
        auth_get.headers().get("content-security-policy").unwrap(),
        "frame-ancestors 'none'"
    );
    assert_eq!(
        auth_get.headers().get("referrer-policy").unwrap(),
        "no-referrer"
    );
    assert_eq!(auth_get.headers().get("cache-control").unwrap(), "no-store");
    let html = auth_get.text().await.unwrap();
    let csrf = extract_hidden_input(&html, "csrf_token").expect("CSRF token in form");

    let mut form = BTreeMap::new();
    form.insert("response_type", "code");
    form.insert("client_id", dcr.client_id.as_str());
    form.insert("redirect_uri", "http://127.0.0.1:49999/callback");
    form.insert(
        "scope",
        "vaults:read notes:read profile:read offline_access",
    );
    form.insert("state", pkce.state.as_str());
    form.insert("code_challenge", pkce.challenge.as_str());
    form.insert("code_challenge_method", "S256");
    form.insert("resource", resource_v1.as_str());
    form.insert("csrf_token", csrf.as_str());
    form.insert("username", "owner");
    form.insert("password", "SuperSecretPass123!");
    form.insert("approve", "true");

    let auth_post = http
        .post(format!("{}/oauth/authorize", handle.base_url))
        .form(&form)
        .send()
        .await
        .unwrap();
    assert_eq!(auth_post.status(), StatusCode::SEE_OTHER);
    let loc = auth_post
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap();
    let cb_url = Url::parse(loc).unwrap();
    let code = cb_url
        .query_pairs()
        .find(|(k, _)| k == "code")
        .map(|(_, v)| v.into_owned())
        .expect("code in redirect");

    // `grant_type=password` MUST be rejected!
    let pw_grant = http
        .post(format!("{}/oauth/token", handle.base_url))
        .form(&[
            ("grant_type", "password"),
            ("username", "owner"),
            ("password", "SuperSecretPass123!"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(pw_grant.status(), StatusCode::BAD_REQUEST);

    // Exchange authorization code with PKCE S256 verifier
    let tok1 = exchange_code(
        &http,
        &format!("{}/oauth/token", handle.base_url),
        &code,
        pkce.verifier.expose(),
        "http://127.0.0.1:49999/callback",
        &dcr.client_id,
        &resource_v1,
    )
    .await
    .expect("token exchange succeeds");
    assert_eq!(tok1.token_type, "Bearer");
    let rt1 = tok1.refresh_token.clone().expect("refresh token issued");

    // Access token works on /v1/vaults, and returns 403 insufficient_scope (with WWW-Authenticate) on write!
    let vaults_ok = http
        .get(format!("{}/v1/vaults", handle.base_url))
        .bearer_auth(&tok1.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(vaults_ok.status(), StatusCode::OK);

    let step_up = http
        .post(format!("{}/v1/vaults/alpha/folders", handle.base_url))
        .bearer_auth(&tok1.access_token)
        .json(&serde_json::json!({"path": "ForbiddenWrite"}))
        .send()
        .await
        .unwrap();
    assert_eq!(step_up.status(), StatusCode::FORBIDDEN);
    let step_www = step_up
        .headers()
        .get("www-authenticate")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(step_www.contains(r#"error="insufficient_scope""#));
    let step_prob: ProblemDetails = step_up.json().await.unwrap();
    assert_eq!(step_prob.code, ProblemCode::InsufficientScope);

    // 5. Refresh token rotation + reuse detection revoking ENTIRE family!
    let tok2 = refresh_oauth_token(
        &http,
        &format!("{}/oauth/token", handle.base_url),
        &rt1,
        Some(&dcr.client_id),
        Some(&resource_v1),
    )
    .await
    .expect("first refresh rotation succeeds");
    let rt2 = tok2.refresh_token.clone().expect("rotated refresh token");
    assert_ne!(rt1, rt2);

    // Presenting old `rt1` again MUST fail AND revoke `rt2` (entire family)!
    let reuse_err = refresh_oauth_token(
        &http,
        &format!("{}/oauth/token", handle.base_url),
        &rt1,
        Some(&dcr.client_id),
        Some(&resource_v1),
    )
    .await;
    assert!(reuse_err.is_err(), "reused refresh token must fail");

    let rt2_after_reuse = refresh_oauth_token(
        &http,
        &format!("{}/oauth/token", handle.base_url),
        &rt2,
        Some(&dcr.client_id),
        Some(&resource_v1),
    )
    .await;
    assert!(
        rt2_after_reuse.is_err(),
        "entire refresh family must be revoked after reuse"
    );

    // 6. Owner RemoteClient using bootstrap PAT verifies audit log + RBAC + Vault ACLs + PAT allowlist!
    let owner_creds = Arc::new(MemoryCredentialStore::new());
    let sid = ServerId::new("srv_auth");
    owner_creds
        .set(
            &sid,
            StoredCredential::PersonalAccessToken {
                token: SecretString::new(owner_pat),
            },
        )
        .unwrap();
    let owner_client = RemoteClient::new(RemoteClientConfig::new(
        sid.clone(),
        &handle.base_url,
        owner_creds,
    ))
    .unwrap();
    owner_client.refresh_session_metadata().await.unwrap();

    let admin = owner_client.admin().expect("owner has AdminClient");
    let audit = admin
        .list_audit_log(
            AuditLogFilter {
                action: Some("oauth.refresh_reuse_detected".into()),
                ..AuditLogFilter::default()
            },
            None,
            Some(10),
        )
        .await
        .unwrap();
    assert!(
        !audit.items.is_empty(),
        "oauth.refresh_reuse_detected must be logged in audit log"
    );

    // Last active owner cannot be demoted, disabled, or deleted (`409 conflict`)!
    let owner_list = admin
        .list_users(UserListFilter::default(), None, Some(20))
        .await
        .unwrap();
    let owner_user = owner_list
        .items
        .iter()
        .find(|u| u.username == "owner")
        .unwrap();
    let demote_err = admin
        .update_user(
            &owner_user.id,
            AdminUpdateUserRequest {
                role: Some(ServerRole::Admin),
                ..AdminUpdateUserRequest::default()
            },
        )
        .await
        .expect_err("cannot demote last owner");
    assert_eq!(
        demote_err.problem().map(|p| p.code),
        Some(ProblemCode::Conflict)
    );
    let del_err = admin
        .delete_user(&owner_user.id)
        .await
        .expect_err("cannot delete last owner");
    assert_eq!(
        del_err.problem().map(|p| p.code),
        Some(ProblemCode::Conflict)
    );

    // Create admin, member, and viewer accounts.
    let admin_user = admin
        .create_user(AdminCreateUserRequest {
            username: "alice_admin".into(),
            display_name: Some("Alice Admin".into()),
            email: None,
            role: ServerRole::Admin,
            password: Some("AlicePass123!".into()),
            external_subject: None,
        })
        .await
        .unwrap()
        .user;

    let member_user = admin
        .create_user(AdminCreateUserRequest {
            username: "bob_member".into(),
            display_name: Some("Bob Member".into()),
            email: None,
            role: ServerRole::Member,
            password: Some("BobPass123!".into()),
            external_subject: None,
        })
        .await
        .unwrap()
        .user;

    let viewer_user = admin
        .create_user(AdminCreateUserRequest {
            username: "carol_viewer".into(),
            display_name: Some("Carol Viewer".into()),
            email: None,
            role: ServerRole::Viewer,
            password: Some("CarolPass123!".into()),
            external_subject: None,
        })
        .await
        .unwrap()
        .user;

    // Viewer cannot receive write/admin vault grant (`422`).
    let viewer_write_err = admin
        .set_user_vault_grant(
            &viewer_user.id,
            &VaultId::new("alpha"),
            VaultPermission::Write,
        )
        .await
        .expect_err("viewer must be capped at Read");
    assert_eq!(
        viewer_write_err.problem().map(|p| p.code),
        Some(ProblemCode::UnprocessableEntity)
    );

    // Grant member `Write` on `alpha`, leave `None` on `beta`.
    admin
        .set_user_vault_grant(
            &member_user.id,
            &VaultId::new("alpha"),
            VaultPermission::Write,
        )
        .await
        .unwrap();

    // Admin cannot modify owner or promote member to owner (`403`).
    let (_, admin_pat) = handle
        .state
        .auth
        .create_pat(
            &admin_user.id,
            "admin-pat".into(),
            OAuthScope::ALL.to_vec(),
            None,
            None,
        )
        .unwrap();
    let admin_creds = Arc::new(MemoryCredentialStore::new());
    admin_creds
        .set(
            &sid,
            StoredCredential::PersonalAccessToken {
                token: SecretString::new(admin_pat),
            },
        )
        .unwrap();
    let admin_client = RemoteClient::new(RemoteClientConfig::new(
        sid.clone(),
        &handle.base_url,
        admin_creds,
    ))
    .unwrap();
    admin_client.refresh_session_metadata().await.unwrap();
    let promote_err = admin_client
        .admin()
        .unwrap()
        .update_user(
            &member_user.id,
            AdminUpdateUserRequest {
                role: Some(ServerRole::Owner),
                ..AdminUpdateUserRequest::default()
            },
        )
        .await
        .expect_err("admin cannot promote to owner");
    assert_eq!(
        promote_err.problem().map(|p| p.code),
        Some(ProblemCode::Forbidden)
    );

    // Member with `VaultPermission::None` on `beta` gets `404 Not Found` (vault privacy!).
    let (_, member_pat) = handle
        .state
        .auth
        .create_pat(
            &member_user.id,
            "member-pat".into(),
            vec![
                OAuthScope::VaultsRead,
                OAuthScope::NotesRead,
                OAuthScope::NotesWrite,
            ],
            None,
            None,
        )
        .unwrap();
    let beta_resp = http
        .get(format!("{}/v1/vaults/beta", handle.base_url))
        .bearer_auth(&member_pat)
        .send()
        .await
        .unwrap();
    assert_eq!(beta_resp.status(), StatusCode::NOT_FOUND);

    // PAT vault_ids allowlist restricts owner's own PAT strictly to `alpha`!
    let scoped_pat = owner_client
        .account()
        .unwrap()
        .create_token(CreatePatRequest {
            name: "alpha-only".into(),
            scopes: vec![OAuthScope::VaultsRead, OAuthScope::NotesRead],
            vault_ids: Some(vec![VaultId::new("alpha")]),
            expires_in_days: Some(7),
        })
        .await
        .unwrap();
    let alpha_ok = http
        .get(format!("{}/v1/vaults/alpha", handle.base_url))
        .bearer_auth(&scoped_pat.token)
        .send()
        .await
        .unwrap();
    assert_eq!(alpha_ok.status(), StatusCode::OK);
    let beta_blocked = http
        .get(format!("{}/v1/vaults/beta", handle.base_url))
        .bearer_auth(&scoped_pat.token)
        .send()
        .await
        .unwrap();
    assert_eq!(beta_blocked.status(), StatusCode::NOT_FOUND);

    handle.shutdown().await;
}

#[tokio::test]
async fn auth_mode_none_and_external_return_501_appropriately() {
    let tmp = tempdir().unwrap();
    let http = reqwest::Client::new();

    // Mode: None -> 501 auth_disabled on /v1/admin/*, /v1/me/tokens, /.well-known/oauth-*, /oauth/*
    let mut cfg_none = ServerConfig::loopback(tmp.path().join("state-none"));
    cfg_none.listen_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg_none.auth_mode = AuthMode::None;
    let h_none = spawn_test_server(cfg_none).await.unwrap();

    for path in [
        "/v1/admin/users",
        "/v1/me/tokens",
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-authorization-server",
        "/.well-known/jwks.json",
    ] {
        let resp = http
            .get(format!("{}{path}", h_none.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED, "GET {path}");
        let prob: ProblemDetails = resp.json().await.unwrap();
        assert_eq!(prob.code, ProblemCode::AuthDisabled, "GET {path}");
    }
    h_none.shutdown().await;

    // Mode: OAuth2External -> /.well-known/oauth-protected-resource works (pointing to external IdP),
    // while /.well-known/oauth-authorization-server, /oauth/*, /v1/me/password return 501 capability_unsupported!
    let mut cfg_ext = ServerConfig::loopback(tmp.path().join("state-ext"));
    cfg_ext.listen_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg_ext.auth_mode = AuthMode::OAuth2External;
    cfg_ext.external_idp_issuer = Some("https://idp.example.com".into());
    let h_ext = spawn_test_server(cfg_ext).await.unwrap();

    let prm: serde_json::Value = http
        .get(format!(
            "{}/.well-known/oauth-protected-resource",
            h_ext.base_url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        prm["authorization_servers"],
        serde_json::json!(["https://idp.example.com"])
    );

    for path in [
        "/.well-known/oauth-authorization-server",
        "/.well-known/jwks.json",
    ] {
        let resp = http
            .get(format!("{}{path}", h_ext.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED, "GET {path}");
        let prob: ProblemDetails = resp.json().await.unwrap();
        assert_eq!(prob.code, ProblemCode::CapabilityUnsupported, "GET {path}");
    }

    let pw_resp = http
        .post(format!("{}/v1/me/password", h_ext.base_url))
        .json(&serde_json::json!({
            "current_password": "old",
            "new_password": "newpassword123"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(pw_resp.status(), StatusCode::NOT_IMPLEMENTED);
    let pw_prob: ProblemDetails = pw_resp.json().await.unwrap();
    assert_eq!(pw_prob.code, ProblemCode::CapabilityUnsupported);

    h_ext.shutdown().await;
}
