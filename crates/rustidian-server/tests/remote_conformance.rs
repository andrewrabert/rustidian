//! End-to-end backend-blind conformance suite running `run_full_vault_conformance`
//! against a live `rustidian-server` over BOTH loopback HTTP and Unix domain socket (`0600`),
//! plus startup fail-closed guard, Range streaming, URI resolution, and zero-vault-pollution checks.

use rustidian_client::{
    ServerClient,
    conformance::{copy_dir_recursive, demo_vault_source_dir, run_full_vault_conformance},
    credentials::MemoryCredentialStore,
    remote::{RemoteClient, RemoteClientConfig},
};
use rustidian_protocol::{AuthMode, ServerId, VaultId};
use rustidian_server::{ServerConfig, spawn_test_server};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
};
use tempfile::tempdir;

fn assert_no_server_files_in_vault(vault_dir: &std::path::Path) {
    for entry in std::fs::read_dir(vault_dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(
            !name.ends_with(".redb")
                && !name.ends_with(".collab")
                && name != ".trash"
                && name != "signing-key.json",
            "unexpected server state file '{name}' inside vault directory!"
        );
    }
}

#[tokio::test]
async fn full_conformance_over_loopback_http() {
    let tmp = tempdir().unwrap();
    let vault_dir = tmp.path().join("demo-copy");
    let state_dir = tmp.path().join("server-state");
    copy_dir_recursive(&demo_vault_source_dir(), &vault_dir).unwrap();

    let mut cfg = ServerConfig::loopback(state_dir);
    cfg.listen_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.initial_vaults.push(("demo".into(), vault_dir.clone()));

    let handle = spawn_test_server(cfg).await.expect("spawn loopback server");
    let creds = Arc::new(MemoryCredentialStore::new());
    let client = RemoteClient::new(RemoteClientConfig::new(
        ServerId::new("srv_loopback"),
        &handle.base_url,
        creds,
    ))
    .expect("create RemoteClient");

    let vid = VaultId::new("demo");
    run_full_vault_conformance(&client, &vid, false)
        .await
        .expect("full vault conformance over loopback HTTP must pass 100%");

    // Verify URI resolution (`obsidian://` and `rustidian://`)
    let resolved = client
        .resolve_uri("obsidian://open?vault=demo&file=Home", None)
        .await
        .expect("resolve obsidian URI");
    assert_eq!(resolved.vault_id, vid);
    assert_eq!(resolved.path.as_ref().map(|p| p.as_str()), Some("Home.md"));

    // Verify RFC 9110 Range header on attachments (`206 Partial Content`)
    let range_resp = reqwest::Client::new()
        .get(format!(
            "{}/v1/vaults/demo/attachments/Images/Dawn.png",
            handle.base_url
        ))
        .header("Range", "bytes=0-7")
        .send()
        .await
        .expect("range request");
    assert_eq!(range_resp.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert!(range_resp.headers().contains_key("content-range"));
    assert_eq!(range_resp.bytes().await.unwrap().len(), 8);

    assert_no_server_files_in_vault(&vault_dir);
    handle.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn full_conformance_over_unix_domain_socket() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempdir().unwrap();
    let vault_dir = tmp.path().join("demo-copy");
    let state_dir = tmp.path().join("server-state");
    let sock_path = tmp.path().join("rustidian.sock");
    copy_dir_recursive(&demo_vault_source_dir(), &vault_dir).unwrap();

    let mut cfg = ServerConfig::loopback(state_dir);
    cfg.unix_socket = Some(sock_path.clone());
    cfg.initial_vaults.push(("demo".into(), vault_dir.clone()));

    let handle = spawn_test_server(cfg).await.expect("spawn UDS server");
    let mode = std::fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "Unix domain socket must have 0600 permissions");

    let creds = Arc::new(MemoryCredentialStore::new());
    let client = RemoteClient::new(RemoteClientConfig::new(
        ServerId::new("srv_uds"),
        format!("unix://{}", sock_path.display()),
        creds,
    ))
    .expect("create UDS RemoteClient");

    let vid = VaultId::new("demo");
    run_full_vault_conformance(&client, &vid, false)
        .await
        .expect("full vault conformance over Unix domain socket must pass 100%");

    assert_no_server_files_in_vault(&vault_dir);
    handle.shutdown().await;
}

#[test]
fn fail_closed_startup_guards() {
    let tmp = tempdir().unwrap();

    // 1. Refuse non-loopback bind when auth_mode == none without explicit opt-in.
    let mut cfg = ServerConfig::loopback(tmp.path().join("s1"));
    cfg.listen_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 4193);
    cfg.auth_mode = AuthMode::None;
    assert!(cfg.validate_startup().is_err());

    cfg.allow_unauthenticated_remote = true;
    assert!(cfg.validate_startup().is_ok());

    // 2. Refuse non-loopback http:// public_base_url in OAuth modes.
    let mut oauth_cfg = ServerConfig::loopback(tmp.path().join("s2"));
    oauth_cfg.auth_mode = AuthMode::OAuth2Embedded;
    oauth_cfg.public_base_url = Some("http://notes.example.com".into());
    assert!(oauth_cfg.validate_startup().is_err());

    oauth_cfg.public_base_url = Some("https://notes.example.com".into());
    assert!(oauth_cfg.validate_startup().is_ok());

    oauth_cfg.public_base_url = Some("http://127.0.0.1:4193".into());
    assert!(oauth_cfg.validate_startup().is_ok());
}

#[tokio::test]
async fn serves_static_web_ui_at_root() {
    let tmp = tempdir().unwrap();
    let web_dir = tmp.path().join("dist");
    std::fs::create_dir_all(&web_dir).unwrap();
    std::fs::write(
        web_dir.join("index.html"),
        "<!doctype html><canvas id=\"canvas\"></canvas>",
    )
    .unwrap();
    std::fs::write(web_dir.join("app_bg.wasm"), b"\0asm\x01\0\0\0").unwrap();

    let mut cfg = ServerConfig::loopback(tmp.path().join("state"));
    cfg.listen_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    cfg.web_dir = Some(web_dir);

    let handle = spawn_test_server(cfg).await.unwrap();
    let client = reqwest::Client::new();

    let index = client
        .get(format!("{}/", handle.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(index.status(), reqwest::StatusCode::OK);
    assert!(index.text().await.unwrap().contains("canvas"));

    let wasm = client
        .get(format!("{}/app_bg.wasm", handle.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(wasm.status(), reqwest::StatusCode::OK);
    assert_eq!(
        wasm.headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/wasm")
    );

    let health = client
        .get(format!("{}/v1/health", handle.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), reqwest::StatusCode::OK);

    handle.shutdown().await;
}
