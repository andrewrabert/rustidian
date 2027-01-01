//! `vault` commands: list, create, info/get, update, delete, status, reindex,
//! config, tree, and watch (real-time event stream).

use crate::{
    cli::VaultCommand,
    context::CliContext,
    error::{CliError, CliResult},
    output::{
        OutputFormat, print_json, print_ndjson_items, print_ndjson_line, print_table,
        print_vault_tree, reject_raw,
    },
};
use rustidian_protocol::{
    CreateVaultRequest, ServerEvent, UpdateVaultRequest, VaultId, VaultPermission,
};
use serde_json::json;
use std::io::IsTerminal;

pub async fn run(ctx: &CliContext, cmd: VaultCommand) -> CliResult {
    reject_raw(ctx.format(), "vault")?;
    match cmd {
        VaultCommand::List => {
            let conn = ctx.connect()?;
            let vaults = conn.client.list_vaults().await?;
            match ctx.format() {
                OutputFormat::Json => print_json(&json!({ "items": vaults })),
                OutputFormat::Ndjson => print_ndjson_items(&vaults),
                OutputFormat::Text => {
                    if vaults.is_empty() {
                        println!("No vaults found.");
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = vaults
                        .iter()
                        .map(|v| {
                            vec![
                                v.id.to_string(),
                                v.name.clone(),
                                v.permission.to_string(),
                                v.note_count.to_string(),
                                v.attachment_count.to_string(),
                                v.folder_count.to_string(),
                            ]
                        })
                        .collect();
                    print_table(
                        &[
                            "ID",
                            "NAME",
                            "PERMISSION",
                            "NOTES",
                            "ATTACHMENTS",
                            "FOLDERS",
                        ],
                        &rows,
                    )
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        VaultCommand::Create {
            name,
            id,
            subdir,
            no_create_if_missing,
            default_permission,
        } => {
            let conn = ctx.connect()?;
            let id = match id {
                Some(raw) => Some(VaultId::validated(raw).map_err(CliError::usage)?),
                None => None,
            };
            let req = CreateVaultRequest {
                id,
                name,
                subdir,
                create_if_missing: !no_create_if_missing,
                default_permission: default_permission
                    .map(Into::into)
                    .unwrap_or(VaultPermission::None),
            };
            let detail = conn.client.create_vault(req).await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&detail),
                OutputFormat::Text => {
                    println!(
                        "Created vault '{}' (id={}, permission={}).",
                        detail.summary.name, detail.summary.id, detail.summary.permission
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        VaultCommand::Info { vault } => {
            let conn = ctx.connect()?;
            let vid = ctx.resolve_vault_id(&conn, vault.as_deref()).await?;
            let vaults = conn.client.list_vaults().await?;
            let summary = vaults
                .into_iter()
                .find(|v| v.id == vid)
                .ok_or_else(|| CliError::not_found(format!("Vault '{vid}' not found.")))?;
            let backend = conn.client.open_vault(&vid).await?;
            let status = backend.vault_status().await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&json!({
                    "id": summary.id,
                    "name": summary.name,
                    "pinned": summary.pinned,
                    "loose": summary.loose,
                    "permission": summary.permission,
                    "note_count": summary.note_count,
                    "attachment_count": summary.attachment_count,
                    "folder_count": summary.folder_count,
                    "revision": status.revision,
                    "content_indexed": status.content_indexed,
                    "capabilities": backend.identity().capabilities,
                })),
                OutputFormat::Text => {
                    println!("id:              {}", summary.id);
                    println!("name:            {}", summary.name);
                    println!("permission:      {}", summary.permission);
                    println!("notes:           {}", summary.note_count);
                    println!("attachments:     {}", summary.attachment_count);
                    println!("folders:         {}", summary.folder_count);
                    println!("revision:        {}", status.revision);
                    println!("content_indexed: {}", status.content_indexed);
                    println!(
                        "realtime_collab: {}",
                        backend.identity().capabilities.realtime_collab
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        VaultCommand::Update {
            vault,
            name,
            pinned,
            default_permission,
            if_match,
        } => {
            let conn = ctx.connect()?;
            let vid = ctx.resolve_vault_id(&conn, vault.as_deref()).await?;
            let req = UpdateVaultRequest {
                name,
                pinned,
                default_permission: default_permission.map(Into::into),
            };
            let detail = conn
                .client
                .update_vault(&vid, req, if_match.as_deref())
                .await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&detail),
                OutputFormat::Text => {
                    println!(
                        "Updated vault '{}' (id={}, etag={}).",
                        detail.summary.name, detail.summary.id, detail.etag
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        VaultCommand::Delete {
            vault,
            delete_files,
        } => {
            let conn = ctx.connect()?;
            let vid = ctx.resolve_vault_id(&conn, Some(&vault)).await?;
            let prompt = if delete_files {
                format!("Permanently unregister vault '{vid}' AND DELETE ALL FILES on disk?")
            } else {
                format!("Unregister vault '{vid}'?")
            };
            ctx.confirm_destructive(&prompt)?;
            conn.client.delete_vault(&vid, delete_files).await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&json!({
                    "deleted": vid,
                    "delete_files": delete_files,
                })),
                OutputFormat::Text => {
                    println!("Deleted vault '{vid}'.");
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        VaultCommand::Status => {
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let status = backend.vault_status().await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&status),
                OutputFormat::Text => {
                    println!("vault_id:        {}", status.vault_id);
                    println!("revision:        {}", status.revision);
                    println!("content_indexed: {}", status.content_indexed);
                    println!("indexing:        {}", status.indexing);
                    println!("processed/total: {}/{}", status.processed, status.total);
                    if let Some(ms) = status.index_time_ms {
                        println!("index_time_ms:   {ms}");
                    }
                    if !status.busy_notes.is_empty() {
                        let list: Vec<&str> =
                            status.busy_notes.iter().map(|p| p.as_str()).collect();
                        println!("busy_notes:      {}", list.join(", "));
                    }
                    if !status.warnings.is_empty() {
                        println!("warnings:        {}", status.warnings.len());
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        VaultCommand::Reindex { wait } => {
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let mut status = backend.reindex(true).await?;
            if wait {
                let mut attempts = 0u32;
                while status.indexing && attempts < 200 {
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    status = backend.vault_status().await?;
                    attempts += 1;
                }
            }
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&status),
                OutputFormat::Text => {
                    println!(
                        "Reindexed vault '{}' (revision={}, content_indexed={}, total={}).",
                        status.vault_id, status.revision, status.content_indexed, status.total
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        VaultCommand::Config => {
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let cfg = backend.vault_config().await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&cfg),
                OutputFormat::Text => {
                    println!("vault_id:               {}", cfg.vault_id);
                    println!("revision:               {}", cfg.revision);
                    println!("attachment_folder_path: {}", cfg.attachment_folder_path);
                    println!(
                        "always_update_links:    {}",
                        cfg.settings.always_update_links
                    );
                    println!("collab.enabled:         {}", cfg.settings.collab.enabled);
                    println!(
                        "collab.max_editors:     {}",
                        cfg.settings.collab.max_editors_per_note
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        VaultCommand::Tree {
            prefix,
            include_timestamps,
        } => {
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let mut tree = backend.vault_tree().await?;
            if let Some(ref p) = prefix {
                let norm = p.trim_matches('/');
                if !norm.is_empty() {
                    let prefix_slash = format!("{norm}/");
                    tree.notes.retain(|n| {
                        n.path.as_str() == norm || n.path.as_str().starts_with(&prefix_slash)
                    });
                    tree.attachments.retain(|a| {
                        a.path.as_str() == norm || a.path.as_str().starts_with(&prefix_slash)
                    });
                    tree.folders
                        .retain(|f| f.as_str() == norm || f.as_str().starts_with(&prefix_slash));
                }
            }
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&tree),
                OutputFormat::Text => {
                    print_vault_tree(&tree, prefix.as_deref(), include_timestamps)
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        VaultCommand::Watch {
            since,
            events,
            no_heartbeat,
        } => {
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let stream = backend.subscribe_events(since.as_deref()).await?;

            // Default to NDJSON when stdout is piped, text when stdout is a TTY (unless explicitly overridden).
            let emit_ndjson = match ctx.global.format {
                Some(OutputFormat::Ndjson | OutputFormat::Json) => true,
                Some(OutputFormat::Text) => false,
                Some(OutputFormat::Raw) => unreachable!(),
                None => ctx.global.json || !std::io::stdout().is_terminal(),
            };

            let ctrl_c = tokio::signal::ctrl_c();
            tokio::pin!(ctrl_c);

            loop {
                tokio::select! {
                    _ = &mut ctrl_c => {
                        return Err(CliError::interrupted());
                    }
                    next = stream.recv() => {
                        let Some(item) = next else {
                            break;
                        };
                        let env = item?;
                        if no_heartbeat && matches!(env.event, ServerEvent::Heartbeat) {
                            continue;
                        }
                        let name = env.event.event_name();
                        if !events.is_empty() && !events.iter().any(|e| e == name) {
                            continue;
                        }
                        if matches!(env.event, ServerEvent::VaultResyncRequired { .. }) && !ctx.config.quiet {
                            eprintln!("Notice: vault.resync_required received (id={}).", env.id);
                        }
                        if emit_ndjson {
                            print_ndjson_line(&env)?;
                        } else {
                            println!(
                                "{} [{}] rev={} {}",
                                env.timestamp.to_rfc3339(),
                                env.id,
                                env.vault_revision,
                                name
                            );
                        }
                    }
                }
            }
            Ok(())
        }
    }
}
