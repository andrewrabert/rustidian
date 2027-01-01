//! `folder`, `entry`, and `trash` commands.

use crate::{
    cli::{EntryCommand, FolderCommand, TrashCommand, UpdateLinksArg},
    context::{CliContext, parse_folder_path, parse_vault_path},
    error::{CliError, CliResult},
    output::{OutputFormat, print_json, print_ndjson_items, print_table, reject_raw},
};
use chrono::Utc;
use rustidian_client::CancellationToken;
use rustidian_protocol::{ConflictResolution, TrashReceipt, TrashReceiptId, VaultPath};
use serde_json::json;

pub async fn run_folder(ctx: &CliContext, cmd: FolderCommand) -> CliResult {
    reject_raw(ctx.format(), "folder")?;
    match cmd {
        FolderCommand::Create { path, no_parents } => {
            let vp = parse_vault_path(&path)?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            if no_parents
                && let Some(parent) = vp.parent()
                && !parent.is_root()
            {
                let tree = backend.vault_tree().await?;
                if !tree.folders.contains(&parent) {
                    return Err(CliError::not_found(format!(
                        "Parent folder '{parent}' does not exist (--no-parents specified)."
                    )));
                }
            }
            let created = backend.create_folder(&vp).await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => {
                    print_json(&json!({ "path": created, "created": true }))
                }
                OutputFormat::Text => {
                    println!("{created}");
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        FolderCommand::Copy {
            from,
            target_parent,
        } => {
            let from_vp = parse_vault_path(&from)?;
            let parent_vp = match target_parent {
                Some(ref p) => parse_folder_path(p.trim_matches('/'))?,
                None => from_vp.parent().unwrap_or_else(VaultPath::root),
            };
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let resp = backend
                .copy_entry(&from_vp, &parent_vp, CancellationToken::new())
                .await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&resp),
                OutputFormat::Text => {
                    println!(
                        "Copied '{}' -> '{}' ({} files).",
                        resp.from, resp.to, resp.copied_files
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}

pub async fn run_entry(ctx: &CliContext, cmd: EntryCommand) -> CliResult {
    reject_raw(ctx.format(), "entry")?;
    match cmd {
        EntryCommand::Rename {
            from,
            to,
            update_links,
            if_match: _,
            lock_id: _,
        } => {
            let from_vp = parse_vault_path(&from)?;
            let to_vp = parse_vault_path(&to)?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;

            let planned = backend.plan_rename(&from_vp, &to_vp).await?;
            if matches!(update_links, UpdateLinksArg::Plan) {
                return match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&planned.plan),
                    OutputFormat::Text => {
                        println!(
                            "Plan: rename '{}' -> '{}' ({} affected entries, {} link rewrites)",
                            planned.plan.from,
                            planned.plan.to,
                            planned.plan.affected_entries.len(),
                            planned.plan.rewrites.len()
                        );
                        for rw in &planned.plan.rewrites {
                            println!("  {} ({} occurrences)", rw.note_path, rw.occurrences);
                        }
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                };
            }

            let do_update_links = match update_links {
                UpdateLinksArg::Yes => true,
                UpdateLinksArg::No => false,
                UpdateLinksArg::Auto => backend
                    .vault_settings()
                    .await
                    .map_or(true, |s| s.always_update_links),
                UpdateLinksArg::Plan => unreachable!(),
            };

            let res = backend
                .execute_rename(&planned.plan_token, do_update_links)
                .await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&json!({
                    "planned": false,
                    "path": res.path,
                    "updated_notes": res.updated_notes,
                    "updated_note_paths": res.updated_note_paths,
                    "warnings": res.warnings,
                })),
                OutputFormat::Text => {
                    println!(
                        "Renamed '{}' -> '{}' (updated {} notes).",
                        from_vp, res.path, res.updated_notes
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        EntryCommand::Move {
            sources,
            to,
            create_folder,
            update_links,
        } => {
            let source_vps: Vec<VaultPath> = sources
                .iter()
                .map(|s| parse_vault_path(s))
                .collect::<CliResult<_>>()?;
            let target_vp = parse_folder_path(to.trim_matches('/'))?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;

            if matches!(update_links, UpdateLinksArg::Plan) {
                let mut plans = Vec::new();
                for src in &source_vps {
                    let name = src.file_name().unwrap_or(src.as_str());
                    let dest = target_vp.join(name)?;
                    let planned = backend.plan_rename(src, &dest).await?;
                    plans.push(planned.plan);
                }
                return match ctx.format() {
                    OutputFormat::Json => print_json(&json!({ "planned": true, "plans": plans })),
                    OutputFormat::Ndjson => print_ndjson_items(&plans),
                    OutputFormat::Text => {
                        for p in &plans {
                            println!(
                                "Plan: move '{}' -> '{}' ({} link rewrites)",
                                p.from,
                                p.to,
                                p.rewrites.len()
                            );
                        }
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                };
            }

            let do_update_links = match update_links {
                UpdateLinksArg::Yes => true,
                UpdateLinksArg::No => false,
                UpdateLinksArg::Auto => backend
                    .vault_settings()
                    .await
                    .map_or(true, |s| s.always_update_links),
                UpdateLinksArg::Plan => unreachable!(),
            };
            let res = backend
                .move_entries(&source_vps, &target_vp, create_folder, do_update_links)
                .await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&res),
                OutputFormat::Text => {
                    for m in &res.moved {
                        println!("{} -> {}", m.from, m.to);
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        EntryCommand::Trash { paths, if_match: _ } => {
            let vps: Vec<VaultPath> = paths
                .iter()
                .map(|p| parse_vault_path(p))
                .collect::<CliResult<_>>()?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let receipt = backend.trash_entries(&vps).await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&receipt),
                OutputFormat::Text => {
                    println!(
                        "Trashed {} entry(ies); trash_id={}",
                        receipt.entries.len(),
                        receipt.trash_id
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}

pub async fn run_trash(ctx: &CliContext, cmd: TrashCommand) -> CliResult {
    reject_raw(ctx.format(), "trash")?;
    match cmd {
        TrashCommand::List { limit, cursor: _ } => {
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let mut entries = backend.list_trash().await?;
            if let Some(lim) = limit {
                entries.truncate(lim as usize);
            }
            match ctx.format() {
                OutputFormat::Json => print_json(&json!({ "items": entries })),
                OutputFormat::Ndjson => print_ndjson_items(&entries),
                OutputFormat::Text => {
                    if entries.is_empty() {
                        println!("Trash is empty.");
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = entries
                        .iter()
                        .map(|e| {
                            vec![
                                e.original_path.to_string(),
                                format!("{:?}", e.kind),
                                e.bytes.to_string(),
                            ]
                        })
                        .collect();
                    print_table(&["ORIGINAL_PATH", "KIND", "BYTES"], &rows)
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        TrashCommand::Restore {
            trash_id,
            target_path,
            on_conflict,
        } => {
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let overwrite = matches!(
                on_conflict.map(Into::into),
                Some(ConflictResolution::Overwrite)
            );
            let receipt = TrashReceipt {
                trash_id: TrashReceiptId::new(trash_id),
                trashed_at: Utc::now(),
                entries: Vec::new(),
            };
            let mut res = backend.restore_trash(&receipt, overwrite).await?;
            if let Some(ref target) = target_path
                && res.restored_paths.len() == 1
            {
                let target_vp = parse_vault_path(target)?;
                if res.restored_paths[0].restored_path != target_vp {
                    let planned = backend
                        .plan_rename(&res.restored_paths[0].restored_path, &target_vp)
                        .await?;
                    let renamed = backend.execute_rename(&planned.plan_token, false).await?;
                    res.restored_paths[0].restored_path = renamed.path;
                }
            }
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&res),
                OutputFormat::Text => {
                    for p in &res.restored_paths {
                        println!("Restored '{}' -> '{}'", p.original_path, p.restored_path);
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}
