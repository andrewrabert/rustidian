//! `admin` commands (auth/role/scope-gated: exit `7` on `auth_mode: none`, exit `4` on insufficient role/scope).

use crate::{
    cli::{
        AdminAuditCommand, AdminClientsCommand, AdminCollabCommand, AdminCommand,
        AdminGrantsCommand, AdminInvitesCommand, AdminUsersCommand,
    },
    context::{CliContext, read_secret_from_stdin},
    error::{CliError, CliResult},
    output::{OutputFormat, print_json, print_ndjson_items, print_table, reject_raw},
};
use chrono::{DateTime, Utc};
use rustidian_client::{AdminCollabSessionFilter, UserListFilter};
use rustidian_protocol::{
    AdminCreateUserRequest, AdminResetPasswordRequest, AdminUpdateUserRequest, AuditLogFilter,
    AuthMode, CreateInviteRequest, UserId, VaultId, VaultPermission,
};
use serde_json::json;
use std::collections::BTreeMap;

pub async fn run(ctx: &CliContext, cmd: AdminCommand) -> CliResult {
    reject_raw(ctx.format(), "admin")?;
    let conn = ctx.connect()?;
    let caps = conn.client.capabilities().await?;
    if caps.auth_mode == AuthMode::None {
        return Err(CliError::auth_disabled(
            "Admin commands require authentication (server auth_mode is 'none').",
        ));
    }
    let Some(admin) = conn.client.admin() else {
        return Err(CliError::forbidden(
            "Admin commands require 'owner' or 'admin' role.",
        ));
    };

    match cmd {
        AdminCommand::Users { command } => match command {
            AdminUsersCommand::List {
                role,
                disabled,
                query,
                limit,
                cursor,
            } => {
                let page = admin
                    .list_users(
                        UserListFilter {
                            q: query,
                            role: role.map(Into::into),
                            disabled,
                        },
                        cursor.as_deref(),
                        limit,
                    )
                    .await?;
                match ctx.format() {
                    OutputFormat::Json => print_json(&page),
                    OutputFormat::Ndjson => print_ndjson_items(&page.items),
                    OutputFormat::Text => {
                        if page.items.is_empty() {
                            return Ok(());
                        }
                        let rows: Vec<Vec<String>> = page
                            .items
                            .iter()
                            .map(|u| {
                                vec![
                                    u.id.to_string(),
                                    u.username.clone(),
                                    u.display_name.clone(),
                                    u.role.to_string(),
                                    if u.disabled { "disabled" } else { "active" }.into(),
                                ]
                            })
                            .collect();
                        print_table(&["ID", "USERNAME", "DISPLAY_NAME", "ROLE", "STATUS"], &rows)
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            AdminUsersCommand::Create {
                username,
                role,
                display_name,
                email,
                password_stdin,
                external_subject,
            } => {
                let password = if password_stdin {
                    Some(read_secret_from_stdin()?)
                } else {
                    None
                };
                let created = admin
                    .create_user(AdminCreateUserRequest {
                        username,
                        display_name,
                        email,
                        role: role.into(),
                        password,
                        external_subject,
                    })
                    .await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&created),
                    OutputFormat::Text => {
                        println!(
                            "Created user '{}' (id={}, role={}).",
                            created.user.username, created.user.id, created.user.role
                        );
                        if let Some(ref tmp) = created.temporary_password {
                            println!("temporary_password: {tmp}");
                        }
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            AdminUsersCommand::Get { user_id } => {
                let user = admin.get_user(&UserId::new(user_id)).await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&user),
                    OutputFormat::Text => {
                        println!("id:           {}", user.id);
                        println!("username:     {}", user.username);
                        println!("display_name: {}", user.display_name);
                        if let Some(ref e) = user.email {
                            println!("email:        {e}");
                        }
                        println!("role:         {}", user.role);
                        println!("disabled:     {}", user.disabled);
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            AdminUsersCommand::Update {
                user_id,
                display_name,
                email,
                role,
                disabled,
            } => {
                let updated = admin
                    .update_user(
                        &UserId::new(user_id),
                        AdminUpdateUserRequest {
                            display_name,
                            email,
                            role: role.map(Into::into),
                            disabled,
                        },
                    )
                    .await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&updated),
                    OutputFormat::Text => {
                        println!(
                            "Updated user '{}' (role={}, disabled={}).",
                            updated.username, updated.role, updated.disabled
                        );
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            AdminUsersCommand::Suspend { user_id } => {
                ctx.confirm_destructive(&format!("Suspend user '{user_id}'?"))?;
                let updated = admin
                    .update_user(
                        &UserId::new(user_id),
                        AdminUpdateUserRequest {
                            disabled: Some(true),
                            ..Default::default()
                        },
                    )
                    .await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&updated),
                    OutputFormat::Text => {
                        println!("Suspended user '{}' ({}).", updated.username, updated.id);
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            AdminUsersCommand::Reactivate { user_id } => {
                let updated = admin
                    .update_user(
                        &UserId::new(user_id),
                        AdminUpdateUserRequest {
                            disabled: Some(false),
                            ..Default::default()
                        },
                    )
                    .await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&updated),
                    OutputFormat::Text => {
                        println!("Reactivated user '{}' ({}).", updated.username, updated.id);
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            AdminUsersCommand::Delete { user_id } => {
                ctx.confirm_destructive(&format!("Permanently delete user '{user_id}'?"))?;
                admin.delete_user(&UserId::new(user_id.clone())).await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => {
                        print_json(&json!({ "deleted": user_id }))
                    }
                    OutputFormat::Text => {
                        println!("Deleted user '{user_id}'.");
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            AdminUsersCommand::ResetPassword {
                user_id,
                password_stdin,
                keep_sessions,
            } => {
                let new_password = if password_stdin {
                    Some(read_secret_from_stdin()?)
                } else {
                    None
                };
                let resp = admin
                    .reset_user_password(
                        &UserId::new(user_id),
                        AdminResetPasswordRequest {
                            new_password,
                            revoke_sessions: !keep_sessions,
                        },
                    )
                    .await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&resp),
                    OutputFormat::Text => {
                        println!(
                            "Password reset for {} (sessions_revoked={}).",
                            resp.user_id, resp.sessions_revoked
                        );
                        if let Some(ref tmp) = resp.temporary_password {
                            println!("temporary_password: {tmp}");
                        }
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            AdminUsersCommand::RevokeSessions {
                user_id,
                include_oauth_tokens,
            } => {
                ctx.confirm_destructive(&format!(
                    "Revoke all active sessions for user '{user_id}'?"
                ))?;
                admin
                    .revoke_user_sessions(&UserId::new(user_id.clone()), Some(include_oauth_tokens))
                    .await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&json!({
                        "user_id": user_id,
                        "revoked": true,
                        "include_oauth_tokens": include_oauth_tokens,
                    })),
                    OutputFormat::Text => {
                        println!("Revoked sessions for '{user_id}'.");
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
        },
        AdminCommand::Grants { command } => match command {
            AdminGrantsCommand::List { user_id } => {
                let grants = admin.list_user_vault_grants(&UserId::new(user_id)).await?;
                match ctx.format() {
                    OutputFormat::Json => print_json(&json!({ "items": grants })),
                    OutputFormat::Ndjson => print_ndjson_items(&grants),
                    OutputFormat::Text => {
                        if grants.is_empty() {
                            return Ok(());
                        }
                        let rows: Vec<Vec<String>> = grants
                            .iter()
                            .map(|g| {
                                vec![
                                    g.vault_id.to_string(),
                                    g.permission.to_string(),
                                    g.updated_at.to_rfc3339(),
                                ]
                            })
                            .collect();
                        print_table(&["VAULT_ID", "PERMISSION", "UPDATED_AT"], &rows)
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            AdminGrantsCommand::Set {
                user_id,
                vault_id,
                permission,
            } => {
                let vid = VaultId::validated(vault_id).map_err(CliError::usage)?;
                let grant = admin
                    .set_user_vault_grant(&UserId::new(user_id), &vid, permission.into())
                    .await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&grant),
                    OutputFormat::Text => {
                        println!(
                            "Granted {}={} to {}.",
                            grant.vault_id, grant.permission, grant.user_id
                        );
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            AdminGrantsCommand::Rm { user_id, vault_id } => {
                let vid = VaultId::validated(vault_id).map_err(CliError::usage)?;
                admin
                    .delete_user_vault_grant(&UserId::new(user_id.clone()), &vid)
                    .await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&json!({
                        "removed": true,
                        "user_id": user_id,
                        "vault_id": vid,
                    })),
                    OutputFormat::Text => {
                        println!("Removed vault grant '{vid}' from '{user_id}'.");
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
        },
        AdminCommand::Invites { command } => match command {
            AdminInvitesCommand::List {
                status,
                cursor,
                limit,
            } => {
                let page = admin
                    .list_invites(status.map(Into::into), cursor.as_deref(), limit)
                    .await?;
                match ctx.format() {
                    OutputFormat::Json => print_json(&page),
                    OutputFormat::Ndjson => print_ndjson_items(&page.items),
                    OutputFormat::Text => {
                        if page.items.is_empty() {
                            return Ok(());
                        }
                        let rows: Vec<Vec<String>> = page
                            .items
                            .iter()
                            .map(|i| {
                                vec![
                                    i.id.clone(),
                                    i.email.clone().unwrap_or_else(|| "-".into()),
                                    i.role.to_string(),
                                    format!("{:?}", i.status),
                                    i.expires_at.to_rfc3339(),
                                ]
                            })
                            .collect();
                        print_table(&["ID", "EMAIL", "ROLE", "STATUS", "EXPIRES_AT"], &rows)
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            AdminInvitesCommand::Create {
                role,
                email,
                grants,
                expires_in_hours,
            } => {
                let mut vault_grants = BTreeMap::new();
                for g in &grants {
                    let (vid_s, perm_s) = g.split_once('=').ok_or_else(|| {
                        CliError::usage(format!(
                            "Invalid --grant '{g}'. Expected <vault_id>=<none|read|write|admin>."
                        ))
                    })?;
                    let vid = VaultId::validated(vid_s.trim()).map_err(CliError::usage)?;
                    let perm = parse_vault_permission(perm_s.trim())?;
                    vault_grants.insert(vid, perm);
                }
                let created = admin
                    .create_invite(CreateInviteRequest {
                        email,
                        role: role.into(),
                        vault_grants,
                        expires_in_hours,
                    })
                    .await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&created),
                    OutputFormat::Text => {
                        println!("id:    {}", created.invite.id);
                        println!("url:   {}", created.invite_url);
                        println!("token: {}", created.invite_token);
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            AdminInvitesCommand::Revoke { invite_id } => {
                ctx.confirm_destructive(&format!("Revoke invite '{invite_id}'?"))?;
                admin.revoke_invite(&invite_id).await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => {
                        print_json(&json!({ "revoked": invite_id }))
                    }
                    OutputFormat::Text => {
                        println!("Revoked invite '{invite_id}'.");
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
        },
        AdminCommand::Clients { command } => match command {
            AdminClientsCommand::List { limit, cursor } => {
                let page = admin.list_oauth_clients(cursor.as_deref(), limit).await?;
                match ctx.format() {
                    OutputFormat::Json => print_json(&page),
                    OutputFormat::Ndjson => print_ndjson_items(&page.items),
                    OutputFormat::Text => {
                        if page.items.is_empty() {
                            return Ok(());
                        }
                        let rows: Vec<Vec<String>> = page
                            .items
                            .iter()
                            .map(|c| {
                                vec![
                                    c.client_id.clone(),
                                    c.client_name.clone(),
                                    format!("{:?}", c.kind),
                                    c.created_at.to_rfc3339(),
                                ]
                            })
                            .collect();
                        print_table(&["CLIENT_ID", "NAME", "KIND", "CREATED_AT"], &rows)
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            AdminClientsCommand::Revoke { client_id } => {
                ctx.confirm_destructive(&format!("Revoke OAuth client '{client_id}'?"))?;
                admin.revoke_oauth_client(&client_id).await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => {
                        print_json(&json!({ "revoked": client_id }))
                    }
                    OutputFormat::Text => {
                        println!("Revoked OAuth client '{client_id}'.");
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
        },
        AdminCommand::Collab { command } => match command {
            AdminCollabCommand::List {
                user_filter,
                cursor,
                limit,
            } => {
                let vault_id = match ctx.global.vault {
                    Some(ref v) => Some(VaultId::validated(v).map_err(CliError::usage)?),
                    None => None,
                };
                let page = admin
                    .list_collab_sessions(
                        AdminCollabSessionFilter {
                            vault_id,
                            user_id: user_filter.map(UserId::new),
                        },
                        cursor.as_deref(),
                        limit,
                    )
                    .await?;
                match ctx.format() {
                    OutputFormat::Json => print_json(&page),
                    OutputFormat::Ndjson => print_ndjson_items(&page.items),
                    OutputFormat::Text => {
                        if page.items.is_empty() {
                            return Ok(());
                        }
                        let rows: Vec<Vec<String>> = page
                            .items
                            .iter()
                            .map(|s| {
                                let paths: Vec<&str> =
                                    s.open_paths.iter().map(|p| p.as_str()).collect();
                                vec![
                                    s.session_id.clone(),
                                    s.vault_id.to_string(),
                                    s.display_name.clone(),
                                    format!("{:?}", s.client_kind),
                                    paths.join(","),
                                ]
                            })
                            .collect();
                        print_table(
                            &["SESSION_ID", "VAULT", "USER", "CLIENT", "OPEN_PATHS"],
                            &rows,
                        )
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            AdminCollabCommand::Disconnect { session_id } => {
                ctx.confirm_destructive(&format!(
                    "Force-disconnect collaborative session '{session_id}'?"
                ))?;
                admin.disconnect_collab_session(&session_id).await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => {
                        print_json(&json!({ "disconnected": session_id }))
                    }
                    OutputFormat::Text => {
                        println!("Disconnected collaborative session '{session_id}'.");
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
        },
        AdminCommand::Audit { command } => match command {
            AdminAuditCommand::List {
                actor_id,
                action,
                since,
                until,
                cursor,
                limit,
            } => {
                let vault_id = match ctx.global.vault {
                    Some(ref v) => Some(VaultId::validated(v).map_err(CliError::usage)?),
                    None => None,
                };
                let parsed_since = match since {
                    Some(ref s) => Some(
                        DateTime::parse_from_rfc3339(s)
                            .map(|d| d.with_timezone(&Utc))
                            .map_err(|e| CliError::usage(format!("Invalid --since: {e}")))?,
                    ),
                    None => None,
                };
                let parsed_until = match until {
                    Some(ref s) => Some(
                        DateTime::parse_from_rfc3339(s)
                            .map(|d| d.with_timezone(&Utc))
                            .map_err(|e| CliError::usage(format!("Invalid --until: {e}")))?,
                    ),
                    None => None,
                };
                let page = admin
                    .list_audit_log(
                        AuditLogFilter {
                            actor_id,
                            action,
                            vault_id,
                            outcome: None,
                            since: parsed_since,
                            until: parsed_until,
                        },
                        cursor.as_deref(),
                        limit,
                    )
                    .await?;
                match ctx.format() {
                    OutputFormat::Json => print_json(&page),
                    OutputFormat::Ndjson => print_ndjson_items(&page.items),
                    OutputFormat::Text => {
                        if page.items.is_empty() {
                            return Ok(());
                        }
                        let rows: Vec<Vec<String>> = page
                            .items
                            .iter()
                            .map(|e| {
                                vec![
                                    e.timestamp.to_rfc3339(),
                                    e.actor_id.clone(),
                                    e.action.clone(),
                                    e.vault_id
                                        .as_ref()
                                        .map_or_else(|| "-".into(), ToString::to_string),
                                    format!("{:?}", e.outcome),
                                ]
                            })
                            .collect();
                        print_table(&["TIMESTAMP", "ACTOR", "ACTION", "VAULT", "OUTCOME"], &rows)
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
        },
    }
}

fn parse_vault_permission(raw: &str) -> CliResult<VaultPermission> {
    match raw.to_ascii_lowercase().as_str() {
        "none" => Ok(VaultPermission::None),
        "read" => Ok(VaultPermission::Read),
        "write" => Ok(VaultPermission::Write),
        "admin" => Ok(VaultPermission::Admin),
        other => Err(CliError::usage(format!(
            "Invalid vault permission '{other}'. Expected none, read, write, or admin."
        ))),
    }
}
