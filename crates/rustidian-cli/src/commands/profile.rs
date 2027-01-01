//! `prefs` and `uri` commands.

use crate::{
    cli::{
        DrawingLibraryCommand, FrecencyCommand, HotkeysCommand, PrefsCommand, ThemeCssCommand,
        UriCommand,
    },
    context::{
        CliContext, parse_vault_path, read_exact_utf8_note_bytes, read_json_source,
        read_raw_bytes_from_source,
    },
    error::{CliError, CliResult},
    output::{
        OutputFormat, print_json, print_ndjson_items, print_raw_bytes, print_table, reject_raw,
    },
};
use rustidian_protocol::{
    DrawingLibraryDto, FrecencyOpenItem, FrecencyRecordRequest, ProfilePreferencesPatch, Revision,
    VaultId,
};
use serde_json::json;
use std::collections::BTreeMap;

pub async fn run_prefs(ctx: &CliContext, cmd: PrefsCommand) -> CliResult {
    match cmd {
        PrefsCommand::Get => {
            reject_raw(ctx.format(), "prefs get")?;
            let conn = ctx.connect()?;
            let prefs = conn.client.profile().get_preferences().await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&prefs),
                OutputFormat::Text => {
                    println!("revision:     {}", prefs.revision);
                    if let Some(ref p) = prefs.preferences.palette {
                        println!("palette:      {p}");
                    }
                    if let Some(a) = prefs.preferences.appearance {
                        println!("appearance:   {a:?}");
                    }
                    if let Some(fs) = prefs.preferences.font_size {
                        println!("font_size:    {fs}");
                    }
                    if let Some(mp) = prefs.preferences.math_percent {
                        println!("math_percent: {mp}");
                    }
                    if let Some(asave) = prefs.preferences.autosave {
                        println!("autosave:     {asave}");
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        PrefsCommand::Set {
            palette,
            appearance,
            font_size,
            math_percent,
            autosave,
            patch_json,
        } => {
            reject_raw(ctx.format(), "prefs set")?;
            let mut patch: ProfilePreferencesPatch = match patch_json {
                Some(ref src) => read_json_source(src)?,
                None => ProfilePreferencesPatch::default(),
            };
            if let Some(v) = palette {
                patch.palette = Some(v);
            }
            if let Some(v) = appearance {
                patch.appearance = Some(v.into());
            }
            if let Some(v) = font_size {
                patch.font_size = Some(v);
            }
            if let Some(v) = math_percent {
                patch.math_percent = Some(v);
            }
            if let Some(v) = autosave {
                patch.autosave = Some(v);
            }
            let conn = ctx.connect()?;
            let updated = conn.client.profile().patch_preferences(patch).await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&updated),
                OutputFormat::Text => {
                    println!("Updated preferences ({}).", updated.revision);
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        PrefsCommand::ThemeCss { command } => match command {
            ThemeCssCommand::Get { raw } => {
                let conn = ctx.connect()?;
                let css = conn.client.profile().get_theme_css().await?;
                if raw || ctx.format() == OutputFormat::Raw {
                    return print_raw_bytes(css.css.as_bytes());
                }
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&css),
                    OutputFormat::Text => print_raw_bytes(css.css.as_bytes()),
                    OutputFormat::Raw => unreachable!(),
                }
            }
            ThemeCssCommand::Set { source, clear } => {
                reject_raw(ctx.format(), "prefs theme-css set")?;
                let css_text = if clear {
                    String::new()
                } else {
                    let src = source.ok_or_else(|| {
                        CliError::usage("Provide a CSS file path or '-', or pass '--clear'.")
                    })?;
                    read_exact_utf8_note_bytes(read_raw_bytes_from_source(&src)?)?
                };
                let conn = ctx.connect()?;
                let updated = conn.client.profile().put_theme_css(css_text).await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&updated),
                    OutputFormat::Text => {
                        println!("Updated theme CSS ({}).", updated.revision);
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
        },
        PrefsCommand::Hotkeys { command } => match command {
            HotkeysCommand::Get => {
                reject_raw(ctx.format(), "prefs hotkeys get")?;
                let conn = ctx.connect()?;
                let hk = conn.client.profile().get_hotkeys().await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&hk),
                    OutputFormat::Text => {
                        let rows: Vec<Vec<String>> = hk
                            .bindings
                            .iter()
                            .map(|(cmd_name, keys)| vec![cmd_name.clone(), keys.join(", ")])
                            .collect();
                        if !rows.is_empty() {
                            print_table(&["COMMAND", "BINDINGS"], &rows)?;
                        }
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            HotkeysCommand::Set { source, merge } => {
                reject_raw(ctx.format(), "prefs hotkeys set")?;
                let val: serde_json::Value = read_json_source(&source)?;
                let incoming: BTreeMap<String, Vec<String>> =
                    if let Some(inner) = val.get("bindings") {
                        serde_json::from_value(inner.clone())?
                    } else {
                        serde_json::from_value(val)?
                    };
                let conn = ctx.connect()?;
                let final_map = if merge {
                    let mut cur = conn.client.profile().get_hotkeys().await?.bindings;
                    for (k, v) in incoming {
                        cur.insert(k, v);
                    }
                    cur
                } else {
                    incoming
                };
                let updated = conn.client.profile().put_hotkeys(final_map).await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&updated),
                    OutputFormat::Text => {
                        println!("Updated hotkeys ({}).", updated.revision);
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
        },
        PrefsCommand::Frecency { command } => match command {
            FrecencyCommand::List { limit } => {
                reject_raw(ctx.format(), "prefs frecency list")?;
                let conn = ctx.connect()?;
                let mut frec = conn.client.profile().get_frecency(limit).await?;
                if let Some(ref vault_filter) = ctx.global.vault {
                    frec.entries
                        .retain(|e| e.vault_id.as_str() == vault_filter.as_str());
                }
                match ctx.format() {
                    OutputFormat::Json => print_json(&frec),
                    OutputFormat::Ndjson => print_ndjson_items(&frec.entries),
                    OutputFormat::Text => {
                        if frec.entries.is_empty() {
                            return Ok(());
                        }
                        let rows: Vec<Vec<String>> = frec
                            .entries
                            .iter()
                            .map(|e| {
                                vec![
                                    e.vault_id.to_string(),
                                    e.path.to_string(),
                                    e.count.to_string(),
                                    format!("{:.2}", e.score),
                                ]
                            })
                            .collect();
                        print_table(&["VAULT", "PATH", "COUNT", "SCORE"], &rows)
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            FrecencyCommand::Record { path, opened_at } => {
                reject_raw(ctx.format(), "prefs frecency record")?;
                let vp = parse_vault_path(&path)?;
                let conn = ctx.connect()?;
                let vid = ctx.resolve_vault_id(&conn, None).await?;
                conn.client
                    .profile()
                    .record_open(FrecencyRecordRequest {
                        opens: vec![FrecencyOpenItem {
                            vault_id: vid.clone(),
                            path: vp.clone(),
                            opened_at_epoch: opened_at,
                        }],
                    })
                    .await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&json!({
                        "recorded": true,
                        "vault_id": vid,
                        "path": vp,
                    })),
                    OutputFormat::Text => {
                        println!("Recorded open for {vid}:{vp}");
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
        },
        PrefsCommand::DrawingLibrary { command } => match command {
            DrawingLibraryCommand::Get { raw } => {
                let conn = ctx.connect()?;
                let lib = conn.client.profile().get_drawing_library().await?;
                if raw || ctx.format() == OutputFormat::Raw {
                    let s = serde_json::to_string_pretty(&lib)?;
                    return print_raw_bytes(s.as_bytes());
                }
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&lib),
                    OutputFormat::Text => {
                        println!(
                            "type={} version={} items={} revision={}",
                            lib.library_type,
                            lib.version,
                            lib.library_items.len(),
                            lib.revision
                        );
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            DrawingLibraryCommand::Set { source, merge } => {
                reject_raw(ctx.format(), "prefs drawing-library set")?;
                let val: serde_json::Value = read_json_source(&source)?;
                let incoming_items: Vec<serde_json::Value> = val
                    .get("library_items")
                    .or_else(|| val.get("libraryItems"))
                    .and_then(serde_json::Value::as_array)
                    .cloned()
                    .or_else(|| val.as_array().cloned())
                    .ok_or_else(|| {
                        CliError::usage(
                            "Expected JSON array or object with 'library_items' / 'libraryItems'.",
                        )
                    })?;
                let conn = ctx.connect()?;
                let mut lib = if merge {
                    let mut cur = conn.client.profile().get_drawing_library().await?;
                    cur.library_items.extend(incoming_items);
                    cur
                } else {
                    DrawingLibraryDto {
                        revision: Revision::new(""),
                        library_type: val
                            .get("type")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("excalidrawlib")
                            .to_owned(),
                        version: val
                            .get("version")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(2) as u32,
                        library_items: incoming_items,
                    }
                };
                lib = conn.client.profile().put_drawing_library(lib).await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&lib),
                    OutputFormat::Text => {
                        println!(
                            "Updated drawing library ({} items, {}).",
                            lib.library_items.len(),
                            lib.revision
                        );
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
        },
    }
}

pub async fn run_uri(ctx: &CliContext, cmd: UriCommand) -> CliResult {
    reject_raw(ctx.format(), "uri")?;
    match cmd {
        UriCommand::Resolve { uri, current_vault } => {
            let conn = ctx.connect()?;
            let cur_vid = match current_vault {
                Some(id) => Some(VaultId::validated(id).map_err(CliError::usage)?),
                None => ctx.resolve_vault_id(&conn, None).await.ok(),
            };
            let resolved = conn.client.resolve_uri(&uri, cur_vid.as_ref()).await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&resolved),
                OutputFormat::Text => {
                    println!("scheme:   {:?}", resolved.scheme);
                    println!("action:   {}", resolved.action);
                    println!("vault_id: {}", resolved.vault_id);
                    if let Some(ref p) = resolved.path {
                        println!("path:     {p}");
                    }
                    if let Some(ref f) = resolved.fragment {
                        println!("fragment: {f}");
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}
