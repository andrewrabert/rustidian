//! Vault metadata commands: `bookmark`, `explorer-order`, `workspace`,
//! `table-layouts`, and `vault-settings`.

use crate::{
    cli::{
        BookmarkCommand, ExplorerOrderCommand, TableLayoutsCommand, VaultSettingsCommand,
        WorkspaceCommand,
    },
    context::{CliContext, parse_vault_path, read_json_source},
    error::{CliError, CliResult},
    output::{OutputFormat, print_json, print_ndjson_items, print_table, reject_raw},
};
use rustidian_client::BookmarkUpdateRequest;
use rustidian_protocol::{
    BookmarkItemDto, ExplorerOrderDto, Revision, TableLayoutsDto, VaultSettingsPatch,
    WorkspaceLayoutDto,
};
use serde_json::json;
use std::collections::BTreeMap;

pub async fn run_bookmark(ctx: &CliContext, cmd: BookmarkCommand) -> CliResult {
    reject_raw(ctx.format(), "bookmark")?;
    let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
    match cmd {
        BookmarkCommand::List => {
            let bms = backend.get_bookmarks().await?;
            match ctx.format() {
                OutputFormat::Json => print_json(&bms),
                OutputFormat::Ndjson => print_ndjson_items(&bms.items),
                OutputFormat::Text => {
                    if bms.items.is_empty() {
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = bms
                        .items
                        .iter()
                        .enumerate()
                        .map(|(i, b)| {
                            vec![
                                i.to_string(),
                                b.path.to_string(),
                                b.title.clone().unwrap_or_else(|| "-".into()),
                            ]
                        })
                        .collect();
                    print_table(&["INDEX", "PATH", "TITLE"], &rows)
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        BookmarkCommand::Add {
            path,
            title,
            index,
            if_match,
        } => {
            let vp = parse_vault_path(&path)?;
            let item = BookmarkItemDto { path: vp, title };
            let updated = if let Some(idx) = index {
                let mut current = backend.get_bookmarks().await?;
                let pos = idx.min(current.items.len());
                current.items.insert(pos, item);
                let expected = if_match
                    .as_deref()
                    .map(Revision::from_etag)
                    .or(Some(current.revision));
                backend
                    .put_bookmarks(current.items, expected.as_ref())
                    .await?
            } else {
                backend.add_bookmark(item).await?
            };
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&updated),
                OutputFormat::Text => {
                    println!(
                        "Bookmarks updated ({} items, {}).",
                        updated.items.len(),
                        updated.revision
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        BookmarkCommand::Update {
            index,
            path,
            title,
            move_to,
            if_match,
        } => {
            let updated = if let Some(ref new_path) = path {
                let mut current = backend.get_bookmarks().await?;
                if index >= current.items.len() {
                    return Err(CliError::not_found(format!(
                        "Bookmark index {index} out of range."
                    )));
                }
                current.items[index].path = parse_vault_path(new_path)?;
                if let Some(t) = title {
                    current.items[index].title = Some(t);
                }
                if let Some(dest) = move_to {
                    let item = current.items.remove(index);
                    let pos = dest.min(current.items.len());
                    current.items.insert(pos, item);
                }
                let expected = if_match
                    .as_deref()
                    .map(Revision::from_etag)
                    .or(Some(current.revision));
                backend
                    .put_bookmarks(current.items, expected.as_ref())
                    .await?
            } else {
                backend
                    .update_bookmark(
                        index,
                        BookmarkUpdateRequest {
                            title,
                            new_index: move_to,
                        },
                    )
                    .await?
            };
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&updated),
                OutputFormat::Text => {
                    println!("Updated bookmark {index} ({}).", updated.revision);
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        BookmarkCommand::Rm { index, if_match: _ } => {
            let updated = backend.delete_bookmark(index).await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&updated),
                OutputFormat::Text => {
                    println!(
                        "Removed bookmark {index} ({} remaining, {}).",
                        updated.items.len(),
                        updated.revision
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        BookmarkCommand::Reorder {
            file,
            indices,
            if_match,
        } => {
            let expected = if_match.as_deref().map(Revision::from_etag);
            let items: Vec<BookmarkItemDto> = if let Some(ref src) = file {
                let raw: serde_json::Value = read_json_source(src)?;
                if let Some(arr) = raw.get("items") {
                    serde_json::from_value(arr.clone())?
                } else {
                    serde_json::from_value(raw)?
                }
            } else if let Some(ref csv) = indices {
                let current = backend.get_bookmarks().await?;
                let order: Vec<usize> = csv
                    .split(',')
                    .map(|s| {
                        s.trim().parse::<usize>().map_err(|_| {
                            CliError::usage(format!("Invalid index '{s}' in --indices."))
                        })
                    })
                    .collect::<CliResult<_>>()?;
                let mut reordered = Vec::with_capacity(order.len());
                for idx in order {
                    let item = current.items.get(idx).ok_or_else(|| {
                        CliError::usage(format!("Bookmark index {idx} out of range."))
                    })?;
                    reordered.push(item.clone());
                }
                reordered
            } else {
                return Err(CliError::usage(
                    "Provide '--file <json|->' or '--indices <csv>'.",
                ));
            };
            let updated = backend.put_bookmarks(items, expected.as_ref()).await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&updated),
                OutputFormat::Text => {
                    println!(
                        "Reordered bookmarks ({} items, {}).",
                        updated.items.len(),
                        updated.revision
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}

pub async fn run_explorer_order(ctx: &CliContext, cmd: ExplorerOrderCommand) -> CliResult {
    reject_raw(ctx.format(), "explorer-order")?;
    let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
    match cmd {
        ExplorerOrderCommand::Get => {
            let order = backend.get_explorer_order().await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&order),
                OutputFormat::Text => {
                    println!("revision: {}", order.revision);
                    for (folder, entries) in &order.order {
                        println!("{folder}: {}", entries.join(", "));
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        ExplorerOrderCommand::Set {
            source,
            merge,
            if_match,
        } => {
            let val: serde_json::Value = read_json_source(&source)?;
            let incoming: BTreeMap<String, Vec<String>> = if let Some(inner) = val.get("order") {
                serde_json::from_value(inner.clone())?
            } else {
                serde_json::from_value(val)?
            };
            let expected = if_match.as_deref().map(Revision::from_etag);
            let final_order = if merge {
                let mut cur = backend.get_explorer_order().await?;
                for (k, v) in incoming {
                    cur.order.insert(k, v);
                }
                cur
            } else {
                ExplorerOrderDto {
                    revision: expected.clone().unwrap_or_else(|| Revision::new("")),
                    order: incoming,
                }
            };
            let updated = backend
                .put_explorer_order(final_order, expected.as_ref())
                .await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&updated),
                OutputFormat::Text => {
                    println!("Updated explorer order ({}).", updated.revision);
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}

pub async fn run_workspace(ctx: &CliContext, cmd: WorkspaceCommand) -> CliResult {
    reject_raw(ctx.format(), "workspace")?;
    let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
    match cmd {
        WorkspaceCommand::List => {
            let list = backend.list_workspaces().await?;
            match ctx.format() {
                OutputFormat::Json => print_json(&list),
                OutputFormat::Ndjson => print_ndjson_items(&list.workspaces),
                OutputFormat::Text => {
                    if list.workspaces.is_empty() {
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = list
                        .workspaces
                        .iter()
                        .map(|w| {
                            vec![
                                if list.active_name.as_deref() == Some(w.name.as_str()) {
                                    "*".into()
                                } else {
                                    String::new()
                                },
                                w.name.clone(),
                                w.layout.tabs.len().to_string(),
                                w.revision.to_string(),
                            ]
                        })
                        .collect();
                    print_table(&["", "NAME", "TABS", "REVISION"], &rows)
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        WorkspaceCommand::Show { name } => {
            let ws = backend.get_workspace(&name).await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&ws),
                OutputFormat::Text => {
                    println!("name:     {}", ws.name);
                    println!("revision: {}", ws.revision);
                    println!("tabs:     {}", ws.layout.tabs.len());
                    println!("active:   {}", ws.layout.active);
                    for (idx, t) in ws.layout.tabs.iter().enumerate() {
                        println!("  [{idx}] {} ({:?}, pinned={})", t.path, t.view, t.pinned);
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        WorkspaceCommand::Save {
            name,
            source,
            activate,
            if_not_exists,
        } => {
            if if_not_exists && backend.get_workspace(&name).await.is_ok() {
                return Err(CliError::conflict(format!(
                    "Workspace '{name}' already exists."
                )));
            }
            let val: serde_json::Value = read_json_source(&source)?;
            let layout: WorkspaceLayoutDto = if let Some(inner) = val.get("layout") {
                serde_json::from_value(inner.clone())?
            } else {
                serde_json::from_value(val)?
            };
            let mut saved = backend.save_workspace(&name, layout).await?;
            if activate {
                saved = backend.activate_workspace(&name).await?;
            }
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&saved),
                OutputFormat::Text => {
                    println!("Saved workspace '{}' ({}).", saved.name, saved.revision);
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        WorkspaceCommand::Rm { name } => {
            backend.delete_workspace(&name).await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => {
                    print_json(&json!({ "deleted": name }))
                }
                OutputFormat::Text => {
                    println!("Deleted workspace '{name}'.");
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        WorkspaceCommand::Activate { name } => {
            let ws = backend.activate_workspace(&name).await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&ws),
                OutputFormat::Text => {
                    println!("Activated workspace '{}' ({}).", ws.name, ws.revision);
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}

pub async fn run_table_layouts(ctx: &CliContext, cmd: TableLayoutsCommand) -> CliResult {
    reject_raw(ctx.format(), "table-layouts")?;
    let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
    match cmd {
        TableLayoutsCommand::Get => {
            let layouts = backend.get_table_layouts().await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&layouts),
                OutputFormat::Text => {
                    println!("revision: {}", layouts.revision);
                    println!("entries:  {}", layouts.layouts.len());
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        TableLayoutsCommand::Set {
            source,
            merge,
            if_match,
        } => {
            let val: serde_json::Value = read_json_source(&source)?;
            let incoming: BTreeMap<String, serde_json::Value> =
                if let Some(inner) = val.get("layouts") {
                    serde_json::from_value(inner.clone())?
                } else {
                    serde_json::from_value(val)?
                };
            let expected = if_match.as_deref().map(Revision::from_etag);
            let final_layouts = if merge {
                let mut cur = backend.get_table_layouts().await?;
                for (k, v) in incoming {
                    cur.layouts.insert(k, v);
                }
                cur
            } else {
                TableLayoutsDto {
                    revision: expected.clone().unwrap_or_else(|| Revision::new("")),
                    layouts: incoming,
                }
            };
            let updated = backend
                .put_table_layouts(final_layouts, expected.as_ref())
                .await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&updated),
                OutputFormat::Text => {
                    println!("Updated table layouts ({}).", updated.revision);
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}

pub async fn run_vault_settings(ctx: &CliContext, cmd: VaultSettingsCommand) -> CliResult {
    reject_raw(ctx.format(), "vault-settings")?;
    let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
    match cmd {
        VaultSettingsCommand::Get => {
            let settings = backend.vault_settings().await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&settings),
                OutputFormat::Text => {
                    println!("revision:                  {}", settings.revision);
                    println!(
                        "always_update_links:       {}",
                        settings.always_update_links
                    );
                    println!("attachment_folder:         {}", settings.attachment_folder);
                    println!("collab.enabled:            {}", settings.collab.enabled);
                    println!(
                        "collab.max_editors:        {}",
                        settings.collab.max_editors_per_note
                    );
                    println!(
                        "collab.flush_debounce_ms:  {}",
                        settings.collab.flush_debounce_ms
                    );
                    println!(
                        "collab.show_agent_presence:{}",
                        settings.collab.show_agent_presence
                    );
                    println!(
                        "collab.excalidraw_crdt:    {}",
                        settings.collab.excalidraw_crdt
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        VaultSettingsCommand::Set {
            always_update_links,
            attachment_folder,
            collab_enabled,
            collab_max_editors,
            collab_flush_ms,
            collab_agent_presence,
            collab_excalidraw_crdt,
            patch_json,
            if_match: _,
        } => {
            if let Some(max_ed) = collab_max_editors
                && !(2..=128).contains(&max_ed)
            {
                return Err(CliError::usage(
                    "--collab-max-editors must be between 2 and 128.",
                ));
            }
            if let Some(flush) = collab_flush_ms
                && !(250..=10_000).contains(&flush)
            {
                return Err(CliError::usage(
                    "--collab-flush-ms must be between 250 and 10000.",
                ));
            }
            let mut patch: VaultSettingsPatch = match patch_json {
                Some(ref src) => read_json_source(src)?,
                None => VaultSettingsPatch::default(),
            };
            if let Some(v) = always_update_links {
                patch.always_update_links = Some(v);
            }
            if let Some(v) = attachment_folder {
                patch.attachment_folder = Some(v);
            }
            if collab_enabled.is_some()
                || collab_max_editors.is_some()
                || collab_flush_ms.is_some()
                || collab_agent_presence.is_some()
                || collab_excalidraw_crdt.is_some()
            {
                let mut cp = patch.collab.unwrap_or_default();
                if let Some(v) = collab_enabled {
                    cp.enabled = Some(v);
                }
                if let Some(v) = collab_max_editors {
                    cp.max_editors_per_note = Some(v);
                }
                if let Some(v) = collab_flush_ms {
                    cp.flush_debounce_ms = Some(v);
                }
                if let Some(v) = collab_agent_presence {
                    cp.show_agent_presence = Some(v);
                }
                if let Some(v) = collab_excalidraw_crdt {
                    cp.excalidraw_crdt = Some(v);
                }
                patch.collab = Some(cp);
            }

            let updated = backend.update_vault_settings(patch).await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&updated),
                OutputFormat::Text => {
                    println!("Updated vault settings ({}).", updated.revision);
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}
