//! `account` commands (capability/auth-gated: exit `7` on `auth_mode: none` or Local Embedded).

use crate::{
    cli::{AccountCommand, AccountConsentsCommand, AccountSessionsCommand, AccountTokensCommand},
    context::{CliContext, parse_scopes_csv, prompt_password, read_passwords_from_fd},
    error::{CliError, CliResult},
    output::{OutputFormat, print_json, print_ndjson_items, print_table, reject_raw},
};
use rustidian_protocol::{
    AuthMode, ChangePasswordRequest, CreatePatRequest, UpdateProfileRequest, VaultId,
};
use serde_json::json;

pub async fn run(ctx: &CliContext, cmd: AccountCommand) -> CliResult {
    reject_raw(ctx.format(), "account")?;
    let conn = ctx.connect()?;
    let caps = conn.client.capabilities().await?;
    if caps.auth_mode == AuthMode::None {
        return Err(CliError::auth_disabled(
            "Account commands require authentication (server auth_mode is 'none').",
        ));
    }
    let Some(account) = conn.client.account() else {
        return Err(CliError::auth_disabled(
            "Account commands are not available on this backend.",
        ));
    };

    match cmd {
        AccountCommand::Me => {
            let me = account.get_me().await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&me),
                OutputFormat::Text => {
                    println!("id:           {}", me.id);
                    println!("username:     {}", me.username);
                    println!("display_name: {}", me.display_name);
                    if let Some(ref email) = me.email {
                        println!("email:        {email}");
                    }
                    println!("role:         {}", me.role);
                    println!("auth_mode:    {}", me.auth_mode);
                    let scopes: Vec<&str> = me.scopes.iter().map(|s| s.as_str()).collect();
                    println!("scopes:       {}", scopes.join(", "));
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        AccountCommand::Update {
            display_name,
            email,
        } => {
            let updated = account
                .update_me(UpdateProfileRequest {
                    display_name,
                    email,
                })
                .await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&updated),
                OutputFormat::Text => {
                    println!(
                        "Updated account '{}' ({}).",
                        updated.username, updated.display_name
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        AccountCommand::Password {
            keep_sessions,
            password_fd,
        } => {
            if caps.auth_mode == AuthMode::OAuth2External {
                return Err(CliError::capability_unsupported(
                    "Password changes are managed by the external identity provider (auth_mode=oauth2-external).",
                ));
            }
            let (current_password, new_password) = match password_fd {
                Some(fd) => read_passwords_from_fd(fd)?,
                None => {
                    let cur = prompt_password("Current password: ")?;
                    let new_pw = prompt_password("New password: ")?;
                    let confirm = prompt_password("Confirm new password: ")?;
                    if new_pw != confirm {
                        return Err(CliError::usage("New password confirmation did not match."));
                    }
                    (cur, new_pw)
                }
            };
            account
                .change_password(ChangePasswordRequest {
                    current_password,
                    new_password,
                    revoke_other_sessions: !keep_sessions,
                })
                .await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&json!({
                    "password_changed": true,
                    "revoked_other_sessions": !keep_sessions,
                })),
                OutputFormat::Text => {
                    println!("Password changed successfully.");
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        AccountCommand::Sessions { command } => match command {
            AccountSessionsCommand::List => {
                let sessions = account.list_sessions().await?;
                match ctx.format() {
                    OutputFormat::Json => print_json(&json!({ "items": sessions })),
                    OutputFormat::Ndjson => print_ndjson_items(&sessions),
                    OutputFormat::Text => {
                        if sessions.is_empty() {
                            return Ok(());
                        }
                        let rows: Vec<Vec<String>> = sessions
                            .iter()
                            .map(|s| {
                                vec![
                                    if s.current { "*".into() } else { String::new() },
                                    s.id.clone(),
                                    s.client_name.clone().unwrap_or_else(|| "-".into()),
                                    s.last_seen_at.to_rfc3339(),
                                ]
                            })
                            .collect();
                        print_table(&["", "SESSION_ID", "CLIENT", "LAST_SEEN"], &rows)
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            AccountSessionsCommand::Revoke { session_id } => {
                account.revoke_session(&session_id).await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => {
                        print_json(&json!({ "revoked": session_id }))
                    }
                    OutputFormat::Text => {
                        println!("Revoked session '{session_id}'.");
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
        },
        AccountCommand::Tokens { command } => match command {
            AccountTokensCommand::List => {
                let tokens = account.list_tokens().await?;
                match ctx.format() {
                    OutputFormat::Json => print_json(&json!({ "items": tokens })),
                    OutputFormat::Ndjson => print_ndjson_items(&tokens),
                    OutputFormat::Text => {
                        if tokens.is_empty() {
                            return Ok(());
                        }
                        let rows: Vec<Vec<String>> = tokens
                            .iter()
                            .map(|t| {
                                let scopes: Vec<&str> =
                                    t.scopes.iter().map(|s| s.as_str()).collect();
                                vec![
                                    t.id.clone(),
                                    t.name.clone(),
                                    t.prefix.clone(),
                                    scopes.join(","),
                                    t.expires_at
                                        .map_or_else(|| "never".into(), |d| d.to_rfc3339()),
                                ]
                            })
                            .collect();
                        print_table(&["ID", "NAME", "PREFIX", "SCOPES", "EXPIRES_AT"], &rows)
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            AccountTokensCommand::Create {
                name,
                scopes,
                vaults,
                expires_in_days,
            } => {
                let parsed_scopes = parse_scopes_csv(&scopes)?;
                let vault_ids = match vaults {
                    Some(ref csv) => {
                        let list: Vec<VaultId> = csv
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|s| VaultId::validated(s).map_err(CliError::usage))
                            .collect::<CliResult<_>>()?;
                        Some(list)
                    }
                    None => None,
                };
                let created = account
                    .create_token(CreatePatRequest {
                        name,
                        scopes: parsed_scopes,
                        vault_ids,
                        expires_in_days,
                    })
                    .await?;
                if !ctx.config.quiet {
                    eprintln!(
                        "Note: save this Personal Access Token now; it will not be shown again."
                    );
                }
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&created),
                    OutputFormat::Text => {
                        println!("{}", created.token);
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            AccountTokensCommand::Revoke { token_id } => {
                ctx.confirm_destructive(&format!("Revoke Personal Access Token '{token_id}'?"))?;
                account.revoke_token(&token_id).await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => {
                        print_json(&json!({ "revoked": token_id }))
                    }
                    OutputFormat::Text => {
                        println!("Revoked token '{token_id}'.");
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
        },
        AccountCommand::Consents { command } => match command {
            AccountConsentsCommand::List => {
                let consents = account.list_oauth_consents().await?;
                match ctx.format() {
                    OutputFormat::Json => print_json(&json!({ "items": consents })),
                    OutputFormat::Ndjson => print_ndjson_items(&consents),
                    OutputFormat::Text => {
                        if consents.is_empty() {
                            return Ok(());
                        }
                        let rows: Vec<Vec<String>> = consents
                            .iter()
                            .map(|c| {
                                let scopes: Vec<&str> =
                                    c.scopes.iter().map(|s| s.as_str()).collect();
                                vec![
                                    c.client_id.clone(),
                                    c.client_name.clone(),
                                    scopes.join(","),
                                    c.granted_at.to_rfc3339(),
                                ]
                            })
                            .collect();
                        print_table(&["CLIENT_ID", "NAME", "SCOPES", "GRANTED_AT"], &rows)
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            AccountConsentsCommand::Revoke { client_id } => {
                ctx.confirm_destructive(&format!(
                    "Revoke OAuth consent and tokens for client '{client_id}'?"
                ))?;
                account.revoke_oauth_consent(&client_id).await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => {
                        print_json(&json!({ "revoked": client_id }))
                    }
                    OutputFormat::Text => {
                        println!("Revoked consent for client '{client_id}'.");
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
        },
    }
}
