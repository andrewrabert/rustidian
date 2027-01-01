//! `server` (alias `profile`) commands: profile management, health, capabilities,
//! OAuth 2.1 PKCE / manual / PAT login, logout, and whoami.

use crate::{
    cli::ServerCommand,
    config::{
        CliProfile, ResolvedBackendTarget, parse_server_spec, save_cli_config, server_id_for_target,
    },
    context::{CliContext, parse_scopes_csv, read_secret_from_stdin, read_tty_line},
    error::{CliError, CliResult},
    output::{OutputFormat, print_json, print_ndjson_items, print_table, reject_raw},
};
use chrono::{Duration, Utc};
use rustidian_client::{
    CredentialStore, SecretString, ServerClient, StoredCredential,
    remote::http::{
        build_authorize_url, discover_oauth, exchange_code, generate_pkce, register_dcr,
        revoke_oauth_token,
    },
};
use rustidian_protocol::{AuthMode, DcrRequest, OAuthScope, PrincipalInfo, ServerRole, UserId};
use serde_json::json;
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use url::Url;

const DEFAULT_OAUTH_SCOPES: &[&str] = &[
    "vaults:read",
    "vaults:write",
    "notes:read",
    "notes:write",
    "notes:delete",
    "recovery:read",
    "recovery:write",
    "profile:read",
    "profile:write",
    "offline_access",
];

pub async fn run(ctx: &CliContext, cmd: ServerCommand) -> CliResult {
    reject_raw(ctx.format(), "server")?;
    match cmd {
        ServerCommand::Add {
            name,
            url_or_path,
            make_active,
        } => {
            if name.trim().is_empty() || name.contains(char::is_whitespace) {
                return Err(CliError::usage(
                    "Profile name must be non-empty and contain no whitespace.",
                ));
            }
            // Validate URI / local:// syntax before writing cli.toml.
            let target =
                parse_server_spec(&url_or_path, Some(&name), ctx.config.allow_insecure_http)?;
            let normalized = match target {
                ResolvedBackendTarget::Local { dir, .. } => format!("local://{}", dir.display()),
                ResolvedBackendTarget::Remote { url, .. } => url,
                ResolvedBackendTarget::Unresolved => unreachable!(),
            };

            let mut cfg = ctx.config.cli_toml.clone();
            let profile = CliProfile {
                server: normalized.clone(),
                default_vault: ctx.global.vault.clone(),
                auth_method: None,
                credential_store: Some("encrypted_file".into()),
                timeout: ctx.global.timeout.clone(),
            };
            cfg.profiles.insert(name.clone(), profile.clone());
            if make_active || cfg.active_profile.is_none() {
                cfg.active_profile = Some(name.clone());
            }
            save_cli_config(&ctx.config.xdg, &cfg)?;

            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&json!({
                    "name": name,
                    "active": cfg.active_profile.as_deref() == Some(name.as_str()),
                    "profile": profile,
                })),
                OutputFormat::Text => {
                    println!(
                        "Added profile '{}' -> {}{}",
                        name,
                        normalized,
                        if cfg.active_profile.as_deref() == Some(name.as_str()) {
                            " (active)"
                        } else {
                            ""
                        }
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        ServerCommand::List => {
            let active = ctx.config.cli_toml.active_profile.as_deref();
            let items: Vec<serde_json::Value> = ctx
                .config
                .cli_toml
                .profiles
                .iter()
                .map(|(name, p)| {
                    json!({
                        "name": name,
                        "active": active == Some(name.as_str()),
                        "server": p.server,
                        "default_vault": p.default_vault,
                        "auth_method": p.auth_method,
                        "credential_store": p.credential_store,
                    })
                })
                .collect();
            match ctx.format() {
                OutputFormat::Json => print_json(&json!({
                    "active_profile": active,
                    "items": items,
                })),
                OutputFormat::Ndjson => print_ndjson_items(&items),
                OutputFormat::Text => {
                    if ctx.config.cli_toml.profiles.is_empty() {
                        println!("No profiles configured.");
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = ctx
                        .config
                        .cli_toml
                        .profiles
                        .iter()
                        .map(|(name, p)| {
                            vec![
                                if active == Some(name.as_str()) {
                                    "*".into()
                                } else {
                                    String::new()
                                },
                                name.clone(),
                                p.server.clone(),
                                p.auth_method.clone().unwrap_or_else(|| "-".into()),
                                p.default_vault.clone().unwrap_or_else(|| "-".into()),
                            ]
                        })
                        .collect();
                    print_table(&["", "NAME", "SERVER", "AUTH", "DEFAULT_VAULT"], &rows)
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        ServerCommand::Use { name } => {
            let mut cfg = ctx.config.cli_toml.clone();
            if !cfg.profiles.contains_key(&name) {
                return Err(CliError::not_found(format!(
                    "Profile '{name}' does not exist."
                )));
            }
            cfg.active_profile = Some(name.clone());
            save_cli_config(&ctx.config.xdg, &cfg)?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => {
                    print_json(&json!({ "active_profile": name }))
                }
                OutputFormat::Text => {
                    println!("Active profile set to '{name}'.");
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        ServerCommand::Show { name } => {
            let target_name = name
                .or_else(|| ctx.global.profile.clone())
                .or_else(|| ctx.config.cli_toml.active_profile.clone());
            let Some(prof_name) = target_name else {
                return Err(CliError::not_found("No active profile configured."));
            };
            let prof = ctx
                .config
                .cli_toml
                .profiles
                .get(&prof_name)
                .ok_or_else(|| CliError::not_found(format!("Profile '{prof_name}' not found.")))?;
            let sid = server_id_for_target(Some(&prof_name), &prof.server);
            let has_creds = ctx.persistent_creds.get(&sid)?.is_some();
            let payload = json!({
                "name": prof_name,
                "active": ctx.config.cli_toml.active_profile.as_deref() == Some(prof_name.as_str()),
                "server": prof.server,
                "default_vault": prof.default_vault,
                "auth_method": prof.auth_method,
                "credential_store": ctx.persistent_creds.backend_label(),
                "has_stored_credentials": has_creds,
                "timeout": prof.timeout,
            });
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&payload),
                OutputFormat::Text => {
                    println!("Profile:          {prof_name}");
                    println!("Server:           {}", prof.server);
                    println!(
                        "Default vault:    {}",
                        prof.default_vault.as_deref().unwrap_or("-")
                    );
                    println!(
                        "Auth method:      {}",
                        prof.auth_method.as_deref().unwrap_or("-")
                    );
                    println!("Credential store: {}", ctx.persistent_creds.backend_label());
                    println!("Stored secrets:   {}", if has_creds { "yes" } else { "no" });
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        ServerCommand::Remove { name } => {
            let mut cfg = ctx.config.cli_toml.clone();
            let Some(prof) = cfg.profiles.get(&name).cloned() else {
                return Err(CliError::not_found(format!("Profile '{name}' not found.")));
            };
            ctx.confirm_destructive(&format!("Remove profile '{name}' ({})?", prof.server))?;
            cfg.profiles.remove(&name);
            if cfg.active_profile.as_deref() == Some(name.as_str()) {
                cfg.active_profile = None;
            }
            let sid = server_id_for_target(Some(&name), &prof.server);
            let _ = ctx.persistent_creds.delete(&sid);
            save_cli_config(&ctx.config.xdg, &cfg)?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => {
                    print_json(&json!({ "removed": name }))
                }
                OutputFormat::Text => {
                    println!("Removed profile '{name}'.");
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        ServerCommand::Health => {
            let conn = ctx.connect()?;
            let health = conn.client.health().await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&health),
                OutputFormat::Text => {
                    println!("status: {:?}", health.status);
                    println!("uptime_seconds: {}", health.uptime_seconds);
                    if let Some(ts) = health.timestamp {
                        println!("timestamp: {ts}");
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        ServerCommand::Capabilities => {
            let conn = ctx.connect()?;
            let caps = conn.client.capabilities().await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&caps),
                OutputFormat::Text => {
                    println!("version: {}", caps.version);
                    println!("api_version: {}", caps.api_version);
                    println!("auth_mode: {}", caps.auth_mode);
                    if let Some(ref issuer) = caps.issuer {
                        println!("issuer: {issuer}");
                    }
                    println!(
                        "mcp_protocol_versions: {}",
                        if caps.mcp_protocol_versions.is_empty() {
                            "-".into()
                        } else {
                            caps.mcp_protocol_versions.join(", ")
                        }
                    );
                    println!(
                        "features: realtime_collab={} sse_events={} file_recovery={} dataview={} excalidraw={} html_import={} oauth_dcr={} oauth_cimd={}",
                        caps.features.realtime_collab,
                        caps.features.sse_events,
                        caps.features.file_recovery,
                        caps.features.dataview_table,
                        caps.features.excalidraw,
                        caps.features.html_import,
                        caps.features.oauth_dcr,
                        caps.features.oauth_cimd,
                    );
                    println!(
                        "limits: max_note_bytes={} max_attachment_bytes={} max_collab_editors={}",
                        caps.limits.max_note_bytes,
                        caps.limits.max_attachment_bytes,
                        caps.limits.max_collab_editors_per_note,
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        ServerCommand::Login {
            scopes,
            no_browser,
            manual,
            token_stdin,
            resource,
        } => run_login(ctx, scopes, no_browser, manual, token_stdin, resource).await,
        ServerCommand::Logout { all } => run_logout(ctx, all).await,
        ServerCommand::Whoami => {
            let conn = ctx.connect()?;
            let caps = conn.client.capabilities().await?;
            let principal = match conn.client.whoami().await? {
                Some(info) => info,
                None if caps.auth_mode == AuthMode::None => PrincipalInfo {
                    user_id: UserId::new("local"),
                    username: "local".into(),
                    display_name: "Local Owner".into(),
                    email: None,
                    role: ServerRole::Owner,
                    auth_mode: AuthMode::None,
                    scopes: OAuthScope::ALL.to_vec(),
                    vault_permissions: BTreeMap::new(),
                },
                None => {
                    return Err(CliError::unauthorized(
                        "Not authenticated. Run 'rustidian-cli server login' or set RUSTIDIAN_TOKEN.",
                    ));
                }
            };
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&principal),
                OutputFormat::Text => {
                    println!("user_id:      {}", principal.user_id);
                    println!("username:     {}", principal.username);
                    println!("display_name: {}", principal.display_name);
                    if let Some(ref email) = principal.email {
                        println!("email:        {email}");
                    }
                    println!("role:         {}", principal.role);
                    println!("auth_mode:    {}", principal.auth_mode);
                    let scopes: Vec<&str> = principal.scopes.iter().map(|s| s.as_str()).collect();
                    println!("scopes:       {}", scopes.join(", "));
                    if !principal.vault_permissions.is_empty() {
                        println!("vault_grants:");
                        for (vid, perm) in &principal.vault_permissions {
                            println!("  {vid}: {perm}");
                        }
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}

async fn run_login(
    ctx: &CliContext,
    scopes: Option<String>,
    no_browser: bool,
    manual: bool,
    token_stdin: bool,
    resource: Option<String>,
) -> CliResult {
    let ResolvedBackendTarget::Remote {
        url,
        server_id,
        profile_name,
        ..
    } = &ctx.config.target
    else {
        if !ctx.config.quiet {
            eprintln!("Local Embedded vault requires no authentication.");
        }
        return Ok(());
    };

    let conn = ctx.connect()?;
    let caps = conn.client.capabilities().await?;
    if caps.auth_mode == AuthMode::None {
        if !ctx.config.quiet {
            eprintln!("Server runs with auth_mode=none; no login required.");
        }
        if ctx.json_mode() {
            print_json(&json!({ "status": "no_auth_required", "auth_mode": "none" }))?;
        }
        return Ok(());
    }

    // Flow 3: Personal Access Token (`--token-stdin` or `--token <pat>`)
    let pat_input = if token_stdin {
        Some(read_secret_from_stdin()?)
    } else {
        ctx.global.token.clone()
    };

    if let Some(pat) = pat_input {
        let verify_client = ctx.connect_remote_with_token(Some(&pat))?;
        let principal = verify_client.whoami().await?.ok_or_else(|| {
            CliError::unauthorized("Token verification failed: server returned no principal.")
        })?;
        ctx.persistent_creds.set(
            server_id,
            StoredCredential::PersonalAccessToken {
                token: SecretString::new(pat),
            },
        )?;
        if let Some(prof_name) = profile_name {
            let mut cfg = ctx.config.cli_toml.clone();
            if let Some(prof) = cfg.profiles.get_mut(prof_name) {
                prof.auth_method = Some("pat".into());
                let _ = save_cli_config(&ctx.config.xdg, &cfg);
            }
        }
        match ctx.format() {
            OutputFormat::Json | OutputFormat::Ndjson => print_json(&json!({
                "status": "authenticated",
                "auth_method": "pat",
                "principal": principal,
            })),
            OutputFormat::Text => {
                println!(
                    "Logged in as {} ({}) using Personal Access Token.",
                    principal.username, principal.role
                );
                Ok(())
            }
            OutputFormat::Raw => unreachable!(),
        }?;
        return Ok(());
    }

    // Flow 1 & 2: OAuth 2.1 PKCE (Loopback or Manual)
    let http = conn.remote_http.as_ref().ok_or_else(|| {
        CliError::capability_unsupported("OAuth login requires an HTTP(S) server.")
    })?;

    let (prm, asm) = discover_oauth(http).await?;
    let target_resource = resource.unwrap_or_else(|| prm.resource.clone());
    let requested_scopes: Vec<String> = match scopes {
        Some(raw) => parse_scopes_csv(&raw)?
            .into_iter()
            .map(|s| s.as_str().to_owned())
            .collect(),
        None => DEFAULT_OAUTH_SCOPES
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
    };
    let scope_refs: Vec<&str> = requested_scopes.iter().map(String::as_str).collect();

    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await?;
    let local_port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{local_port}/callback");

    let reg_endpoint = asm.registration_endpoint.as_deref().ok_or_else(|| {
        CliError::capability_unsupported(
            "Server does not advertise an OAuth 2.1 registration_endpoint for dynamic client registration.",
        )
    })?;
    let dcr = register_dcr(
        http.reqwest_client(),
        reg_endpoint,
        &DcrRequest {
            client_name: Some("rustidian-cli".into()),
            redirect_uris: vec![redirect_uri.clone()],
            grant_types: vec!["authorization_code".into(), "refresh_token".into()],
            response_types: vec!["code".into()],
            token_endpoint_auth_method: Some("none".into()),
            scope: Some(requested_scopes.join(" ")),
            client_uri: None,
            software_id: Some("rustidian-cli".into()),
            software_version: Some(env!("CARGO_PKG_VERSION").into()),
        },
    )
    .await?;

    let pkce = generate_pkce();
    let auth_url = build_authorize_url(
        &asm.authorization_endpoint,
        &dcr.client_id,
        &redirect_uri,
        &scope_refs,
        &target_resource,
        &pkce,
    )?;

    let code = if no_browser || manual {
        eprintln!("Open this URL in a browser to authorize rustidian-cli:");
        eprintln!("  {auth_url}");
        let pasted = read_tty_line("Paste the redirected URL or authorization code: ")?;
        extract_code_from_manual_input(&pasted, &pkce.state)?
    } else {
        if !ctx.config.quiet {
            eprintln!("Opening browser for OAuth 2.1 authorization...");
            eprintln!("If the browser does not open, visit:\n  {auth_url}");
        }
        let _ = try_open_browser(&auth_url);
        wait_for_loopback_callback(listener, &pkce.state).await?
    };

    let token_resp = exchange_code(
        http.reqwest_client(),
        &asm.token_endpoint,
        &code,
        pkce.verifier.expose(),
        &redirect_uri,
        &dcr.client_id,
        &target_resource,
    )
    .await?;

    let expires_at = Some(Utc::now() + Duration::seconds(token_resp.expires_in as i64));
    let granted_scopes: Vec<String> = token_resp
        .scope
        .split_whitespace()
        .map(ToOwned::to_owned)
        .collect();
    ctx.persistent_creds.set(
        server_id,
        StoredCredential::OAuth2 {
            access_token: SecretString::new(token_resp.access_token),
            refresh_token: token_resp.refresh_token.map(SecretString::new),
            expires_at,
            client_id: Some(dcr.client_id),
            resource: Some(target_resource),
            token_endpoint: Some(asm.token_endpoint),
            revocation_endpoint: asm.revocation_endpoint,
            scopes: granted_scopes.clone(),
        },
    )?;

    if let Some(prof_name) = profile_name {
        let mut cfg = ctx.config.cli_toml.clone();
        if let Some(prof) = cfg.profiles.get_mut(prof_name) {
            prof.auth_method = Some("oauth2".into());
            let _ = save_cli_config(&ctx.config.xdg, &cfg);
        }
    }

    let authed_conn = ctx.connect()?;
    let principal = authed_conn.client.whoami().await?;

    match ctx.format() {
        OutputFormat::Json | OutputFormat::Ndjson => print_json(&json!({
            "status": "authenticated",
            "auth_method": "oauth2",
            "server": url,
            "scopes": granted_scopes,
            "principal": principal,
        })),
        OutputFormat::Text => {
            if let Some(p) = principal {
                println!("Logged in as {} ({}) to {}.", p.username, p.role, url);
            } else {
                println!("Logged in to {url}.");
            }
            Ok(())
        }
        OutputFormat::Raw => unreachable!(),
    }
}

async fn run_logout(ctx: &CliContext, all: bool) -> CliResult {
    let mut cleared = Vec::new();
    if all {
        for (name, prof) in &ctx.config.cli_toml.profiles {
            let sid = server_id_for_target(Some(name), &prof.server);
            if let Ok(Some(cred)) = ctx.persistent_creds.get(&sid) {
                best_effort_revoke(&cred).await;
                let _ = ctx.persistent_creds.delete(&sid);
                cleared.push(name.clone());
            }
        }
    } else if let ResolvedBackendTarget::Remote {
        server_id,
        profile_name,
        url,
        ..
    } = &ctx.config.target
    {
        if let Ok(Some(cred)) = ctx.persistent_creds.get(server_id) {
            best_effort_revoke(&cred).await;
        }
        let _ = ctx.persistent_creds.delete(server_id);
        cleared.push(profile_name.clone().unwrap_or_else(|| url.clone()));
    }

    match ctx.format() {
        OutputFormat::Json | OutputFormat::Ndjson => print_json(&json!({
            "logged_out": cleared,
        })),
        OutputFormat::Text => {
            if cleared.is_empty() {
                println!("No stored credentials to clear.");
            } else {
                println!("Cleared stored credentials for: {}", cleared.join(", "));
            }
            Ok(())
        }
        OutputFormat::Raw => unreachable!(),
    }
}

async fn best_effort_revoke(cred: &StoredCredential) {
    if let StoredCredential::OAuth2 {
        access_token,
        refresh_token,
        client_id,
        revocation_endpoint: Some(endpoint),
        ..
    } = cred
    {
        let client = reqwest::Client::new();
        if let Some(rt) = refresh_token {
            let _ = revoke_oauth_token(&client, endpoint, rt.expose(), client_id.as_deref()).await;
        }
        let _ = revoke_oauth_token(
            &client,
            endpoint,
            access_token.expose(),
            client_id.as_deref(),
        )
        .await;
    }
}

fn extract_code_from_manual_input(raw: &str, expected_state: &str) -> CliResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::usage("Empty authorization code or redirect URL."));
    }
    if let Ok(parsed) = Url::parse(trimmed) {
        let mut code = None;
        let mut state = None;
        for (k, v) in parsed.query_pairs() {
            if k == "code" {
                code = Some(v.into_owned());
            } else if k == "state" {
                state = Some(v.into_owned());
            } else if k == "error" {
                return Err(CliError::unauthorized(format!("Authorization failed: {v}")));
            }
        }
        if let Some(st) = state
            && st != expected_state
        {
            return Err(CliError::unauthorized(
                "OAuth state mismatch (possible CSRF); aborting login.",
            ));
        }
        return code.ok_or_else(|| {
            CliError::usage("Redirect URL did not contain a 'code' query parameter.")
        });
    }
    Ok(trimmed.to_owned())
}

async fn wait_for_loopback_callback(
    listener: TcpListener,
    expected_state: &str,
) -> CliResult<String> {
    let (mut stream, _) = listener
        .accept()
        .await
        .map_err(|e| CliError::transport(format!("OAuth loopback accept failed: {e}")))?;
    let mut buf = [0u8; 8192];
    let n = stream.read(&mut buf).await?;
    let req_text = String::from_utf8_lossy(&buf[..n]);
    let request_line = req_text.lines().next().unwrap_or("");
    let target = request_line.split_whitespace().nth(1).unwrap_or("/");
    let fake_url = format!("http://127.0.0.1{target}");
    let parsed = extract_code_from_manual_input(&fake_url, expected_state);

    let (status, body) = match &parsed {
        Ok(_) => (
            "200 OK",
            "<html><body><h2>Rustidian CLI signed in.</h2><p>You can close this window.</p></body></html>",
        ),
        Err(_) => (
            "400 Bad Request",
            "<html><body><h2>Rustidian CLI sign-in failed.</h2><p>Check your terminal.</p></body></html>",
        ),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
    parsed
}

fn try_open_browser(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    };
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    Ok(())
}
