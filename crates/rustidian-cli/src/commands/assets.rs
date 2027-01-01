//! `attachment` and `drawing` commands.

use crate::{
    cli::{AttachmentCommand, DrawingCommand},
    context::{
        CliContext, parse_folder_path, parse_vault_path, read_exact_utf8_note_bytes,
        read_raw_bytes_from_source,
    },
    error::{CliError, CliResult},
    output::{
        OutputFormat, print_json, print_ndjson_items, print_raw_bytes, print_table, reject_raw,
    },
};
use chrono::{DateTime, Utc};
use rustidian_protocol::{
    ConflictResolution, CreateDrawingRequest, ImportAttachmentRequest, Revision, SaveNoteRequest,
};
use serde_json::json;
use std::{fs, io::IsTerminal, path::Path};

pub async fn run_attachment(ctx: &CliContext, cmd: AttachmentCommand) -> CliResult {
    match cmd {
        AttachmentCommand::List {
            prefix,
            cursor: _,
            limit,
        } => {
            reject_raw(ctx.format(), "attachment list")?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let mut items = backend.list_attachments().await?;
            if let Some(ref p) = prefix {
                let norm = p.trim_matches('/');
                if !norm.is_empty() {
                    let slash = format!("{norm}/");
                    items
                        .retain(|a| a.path.as_str() == norm || a.path.as_str().starts_with(&slash));
                }
            }
            if let Some(lim) = limit {
                items.truncate(lim as usize);
            }
            match ctx.format() {
                OutputFormat::Json => print_json(&json!({ "items": items })),
                OutputFormat::Ndjson => print_ndjson_items(&items),
                OutputFormat::Text => {
                    if items.is_empty() {
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = items
                        .iter()
                        .map(|a| {
                            vec![
                                a.path.to_string(),
                                a.content_type.clone(),
                                a.bytes.to_string(),
                                a.revision.to_string(),
                            ]
                        })
                        .collect();
                    print_table(&["PATH", "MIME", "BYTES", "REVISION"], &rows)
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        AttachmentCommand::Get {
            path,
            output,
            force,
            range,
        } => {
            let vp = parse_vault_path(&path)?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let att = backend.read_attachment(&vp).await?;
            let slice = match range {
                Some(ref r) => slice_byte_range(&att.bytes, r)?,
                None => att.bytes.as_slice(),
            };

            if let Some(ref dest) = output {
                fs::write(dest, slice)?;
                if ctx.json_mode() {
                    print_json(&json!({
                        "path": att.path,
                        "output": dest.display().to_string(),
                        "bytes": slice.len(),
                        "content_type": att.content_type,
                        "revision": att.revision,
                    }))?;
                } else if !ctx.config.quiet {
                    eprintln!("Wrote {} bytes to '{}'.", slice.len(), dest.display());
                }
                return Ok(());
            }

            if ctx.json_mode() {
                use base64::Engine as _;
                return print_json(&json!({
                    "path": att.path,
                    "content_type": att.content_type,
                    "revision": att.revision,
                    "sha256": att.sha256,
                    "bytes": slice.len(),
                    "data_base64": base64::engine::general_purpose::STANDARD.encode(slice),
                }));
            }

            if std::io::stdout().is_terminal() && !force {
                return Err(CliError::usage(
                    "Refusing to write binary attachment bytes to a TTY. Pass '-o <file>' or '--force'.",
                ));
            }
            print_raw_bytes(slice)
        }
        AttachmentCommand::Put {
            path,
            source,
            mime,
            create_parents: _,
            if_match,
            lock_id,
        } => {
            reject_raw(ctx.format(), "attachment put")?;
            let vp = parse_vault_path(&path)?;
            let bytes = read_raw_bytes_from_source(&source)?;
            let expected = if_match.as_deref().map(Revision::from_etag);
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let summary = backend
                .put_attachment(
                    &vp,
                    bytes,
                    mime.as_deref(),
                    expected.as_ref(),
                    lock_id.as_deref(),
                )
                .await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&summary),
                OutputFormat::Text => {
                    println!(
                        "{} ({} bytes, {})",
                        summary.path, summary.bytes, summary.revision
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        AttachmentCommand::Import {
            source,
            filename,
            for_note,
            folder,
            mime,
        } => {
            reject_raw(ctx.format(), "attachment import")?;
            if source == "-" && filename.is_none() {
                return Err(CliError::usage(
                    "'--filename <name>' is required when importing an attachment from stdin ('-').",
                ));
            }
            let bytes = read_raw_bytes_from_source(&source)?;
            let file_name = filename.or_else(|| {
                Path::new(&source)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            });
            let folder_vp = match folder {
                Some(ref f) => Some(parse_folder_path(f.trim_matches('/'))?),
                None => None,
            };
            let source_note = match for_note {
                Some(ref n) => Some(parse_vault_path(n)?),
                None => None,
            };
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let summary = backend
                .import_attachment(ImportAttachmentRequest {
                    path: None,
                    folder: folder_vp,
                    file_name,
                    content_type: mime,
                    bytes,
                    source_note,
                })
                .await?;
            let embed = format!("![[{}]]", summary.path);
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&json!({
                    "attachment": summary,
                    "embed": embed,
                })),
                OutputFormat::Text => {
                    println!("{}  {}", summary.path, embed);
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}

pub async fn run_drawing(ctx: &CliContext, cmd: DrawingCommand) -> CliResult {
    match cmd {
        DrawingCommand::Create { folder, title, now } => {
            reject_raw(ctx.format(), "drawing create")?;
            let folder_vp = match folder {
                Some(ref f) => Some(parse_folder_path(f.trim_matches('/'))?),
                None => None,
            };
            let parsed_now = match now {
                Some(ref s) => Some(
                    DateTime::parse_from_rfc3339(s)
                        .map(|d| d.with_timezone(&Utc))
                        .map_err(|e| CliError::usage(format!("Invalid RFC 3339 --now: {e}")))?,
                ),
                None => None,
            };
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let doc = backend
                .create_drawing(CreateDrawingRequest {
                    folder: folder_vp,
                    title,
                    now: parsed_now,
                })
                .await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&doc),
                OutputFormat::Text => {
                    println!("{} ({})", doc.path, doc.revision);
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        DrawingCommand::Read {
            path,
            scene_json,
            raw,
        } => {
            let vp = parse_vault_path(&path)?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let doc = backend.read_note(&vp).await?;
            if scene_json {
                let scene = extract_excalidraw_scene_json(&doc.content)?;
                if raw || ctx.format() == OutputFormat::Raw {
                    return print_raw_bytes(scene.as_bytes());
                }
                let val: serde_json::Value = serde_json::from_str(&scene)?;
                return print_json(&val);
            }
            if raw || ctx.format() == OutputFormat::Raw {
                return print_raw_bytes(doc.content.as_bytes());
            }
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&doc),
                OutputFormat::Text => print_raw_bytes(doc.content.as_bytes()),
                OutputFormat::Raw => unreachable!(),
            }
        }
        DrawingCommand::Write {
            path,
            source,
            file,
            scene_json,
            if_match,
            if_not_exists,
            on_conflict,
            lock_id,
        } => {
            reject_raw(ctx.format(), "drawing write")?;
            let vp = parse_vault_path(&path)?;
            let raw_bytes = if let Some(ref f) = file {
                fs::read(f)?
            } else if let Some(ref src) = source {
                read_raw_bytes_from_source(src)?
            } else {
                return Err(CliError::usage(
                    "Provide '-' (stdin) or '--file <path>' for drawing write.",
                ));
            };
            let text = read_exact_utf8_note_bytes(raw_bytes)?;
            let content = if scene_json {
                // Validate JSON and wrap into canonical `.excalidraw.md` format.
                let val: serde_json::Value = serde_json::from_str(&text)?;
                let pretty = serde_json::to_string_pretty(&val)?;
                wrap_excalidraw_scene_json(&pretty)
            } else {
                text
            };

            let (expected_revision, policy) = if let Some(ref rev) = if_match {
                (
                    Some(Revision::from_etag(rev)),
                    on_conflict
                        .map(Into::into)
                        .unwrap_or(ConflictResolution::Fail),
                )
            } else if if_not_exists {
                (
                    None,
                    on_conflict
                        .map(Into::into)
                        .unwrap_or(ConflictResolution::Fail),
                )
            } else {
                (
                    None,
                    on_conflict
                        .map(Into::into)
                        .unwrap_or(ConflictResolution::Overwrite),
                )
            };

            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let saved = backend
                .save_note(SaveNoteRequest {
                    path: Some(vp),
                    content,
                    expected_revision,
                    on_conflict: policy,
                    mutation_id: None,
                    lock_id,
                })
                .await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&saved),
                OutputFormat::Text => {
                    println!("{} ({})", saved.path, saved.revision);
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}

fn slice_byte_range<'a>(bytes: &'a [u8], range: &str) -> CliResult<&'a [u8]> {
    let trimmed = range.trim().strip_prefix("bytes=").unwrap_or(range.trim());
    let (start_s, end_s) = trimmed.split_once('-').ok_or_else(|| {
        CliError::usage(format!(
            "Invalid --range '{range}'. Expected <start>-<end>."
        ))
    })?;
    let start: usize = if start_s.is_empty() {
        0
    } else {
        start_s
            .parse()
            .map_err(|_| CliError::usage(format!("Invalid range start in '{range}'.")))?
    };
    if start >= bytes.len() {
        return Err(CliError::usage(format!(
            "Range start {start} exceeds attachment size ({} bytes).",
            bytes.len()
        )));
    }
    let end = if end_s.is_empty() {
        bytes.len() - 1
    } else {
        let parsed: usize = end_s
            .parse()
            .map_err(|_| CliError::usage(format!("Invalid range end in '{range}'.")))?;
        parsed.min(bytes.len().saturating_sub(1))
    };
    if end < start {
        return Err(CliError::usage(format!(
            "Invalid --range '{range}': end < start."
        )));
    }
    Ok(&bytes[start..=end])
}

fn extract_excalidraw_scene_json(markdown: &str) -> CliResult<String> {
    if let Some(idx) = markdown.find("```json") {
        let after = &markdown[idx + "```json".len()..];
        let body = after.trim_start_matches(['\r', '\n']);
        if let Some(end) = body.find("```") {
            return Ok(body[..end].trim().to_owned());
        }
    }
    if markdown.trim_start().starts_with('{') {
        return Ok(markdown.trim().to_owned());
    }
    Err(CliError::usage(
        "No uncompressed ```json Excalidraw scene block found in drawing file.",
    ))
}

fn wrap_excalidraw_scene_json(pretty_json: &str) -> String {
    format!(
        "---\n\nexcalidraw-plugin: parsed\ntags: [excalidraw]\n\n---\n==⚠  Switch to EXCALIDRAW VIEW in the MORE OPTIONS menu of this document. ⚠==\n\n# Drawing\n```json\n{pretty_json}\n```\n%%\n"
    )
}
