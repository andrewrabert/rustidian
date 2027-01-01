//! `note` commands: list, create, read, write, patch, append, edit (CAS & CRDT),
//! duplicate, import-html, outline, blocks, links, backlinks, and prop {get, set, rm}.

use crate::{
    cli::{MergeModeArg, NoteCommand, NoteSortArg, PropCommand, PropTypeArg},
    context::{
        CliContext, parse_folder_path, parse_vault_path, read_exact_utf8_note_bytes,
        read_json_source, read_note_payload, read_raw_bytes_from_source, read_tty_line,
    },
    error::{CliError, CliResult},
    output::{
        OutputFormat, print_json, print_ndjson_items, print_raw_bytes, print_table, reject_raw,
    },
};
use rustidian_client::{NoteListFilter, VaultBackend};
use rustidian_protocol::{
    ByteRangeEdit, ConflictResolution, CreateNoteRequest, ImportHtmlRequest, NoteDocumentDto,
    NotePatchRequest, ProblemCode, Revision, SaveNoteRequest, VaultPath,
};
use serde_json::json;
use std::{
    env, fs,
    io::{IsTerminal, Write},
    path::Path,
    process::Command as ProcessCommand,
};

pub async fn run(ctx: &CliContext, cmd: NoteCommand) -> CliResult {
    match cmd {
        NoteCommand::List {
            prefix,
            tag,
            sort,
            limit,
            cursor,
        } => {
            reject_raw(ctx.format(), "note list")?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let prefix_vp = match prefix {
                Some(ref p) if !p.trim().is_empty() => {
                    Some(parse_folder_path(p.trim_matches('/'))?)
                }
                _ => None,
            };
            let mut page = backend
                .list_notes(NoteListFilter {
                    prefix: prefix_vp,
                    tag,
                    cursor,
                    limit,
                })
                .await?;
            if let Some(s) = sort {
                match s {
                    NoteSortArg::Path => page.items.sort_by(|a, b| a.path.cmp(&b.path)),
                    NoteSortArg::Modified => {
                        page.items.sort_by_key(|n| std::cmp::Reverse(n.modified_at))
                    }
                    NoteSortArg::Created => {
                        page.items.sort_by_key(|n| std::cmp::Reverse(n.created_at))
                    }
                    NoteSortArg::Size => page.items.sort_by_key(|n| std::cmp::Reverse(n.bytes)),
                }
            }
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
                        .map(|n| {
                            vec![
                                n.path.to_string(),
                                n.bytes.to_string(),
                                n.modified_at.to_rfc3339(),
                                n.tags.join(","),
                                n.revision.to_string(),
                            ]
                        })
                        .collect();
                    print_table(&["PATH", "BYTES", "MODIFIED", "TAGS", "REVISION"], &rows)
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        NoteCommand::Create {
            path,
            folder,
            content,
            file,
            stdin,
            on_conflict,
            auto_suffix,
            print_revision,
        } => {
            reject_raw(ctx.format(), "note create")?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let body = if content.is_some() || file.is_some() || stdin {
                read_note_payload(None, file.as_deref(), content.as_deref(), stdin)?
            } else {
                String::new()
            };
            let vp = match path {
                Some(ref p) => Some(parse_vault_path(p)?),
                None => None,
            };
            let folder_vp = match folder {
                Some(ref f) => Some(parse_folder_path(f.trim_matches('/'))?),
                None => None,
            };
            let policy = if auto_suffix {
                ConflictResolution::Copy
            } else {
                on_conflict
                    .map(Into::into)
                    .unwrap_or(ConflictResolution::Fail)
            };
            let doc = backend
                .create_note(CreateNoteRequest {
                    path: vp,
                    folder: folder_vp,
                    content: body,
                    on_conflict: policy,
                })
                .await?;
            if print_revision {
                println!("{}", doc.revision);
                return Ok(());
            }
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&doc),
                OutputFormat::Text => {
                    println!("{} ({})", doc.path, doc.revision);
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        NoteCommand::Read {
            path,
            offset,
            limit,
            raw,
            metadata_only,
        } => {
            let vp = parse_vault_path(&path)?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let mut doc = backend.read_note(&vp).await?;

            // Apply UTF-8 character-boundary byte slicing if --offset or --limit is provided.
            if offset.is_some() || limit.is_some() {
                slice_note_doc_utf8(&mut doc, offset, limit);
            }

            let effective_raw = raw || ctx.format() == OutputFormat::Raw;
            if effective_raw {
                if metadata_only {
                    return Err(CliError::usage(
                        "'--raw' cannot be combined with '--metadata-only'.",
                    ));
                }
                return print_raw_bytes(doc.content.as_bytes());
            }

            if metadata_only {
                let meta = json!({
                    "path": doc.path,
                    "title": doc.title,
                    "aliases": doc.aliases,
                    "tags": doc.tags,
                    "revision": doc.revision,
                    "sha256": doc.sha256,
                    "bytes": doc.bytes,
                    "total_bytes": doc.total_bytes,
                    "modified_at": doc.modified_at,
                    "created_at": doc.created_at,
                    "paged": doc.paged,
                });
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&meta),
                    OutputFormat::Text => {
                        println!("path:        {}", doc.path);
                        println!("title:       {}", doc.title);
                        println!("revision:    {}", doc.revision);
                        println!("bytes:       {}", doc.bytes);
                        println!("modified_at: {}", doc.modified_at);
                        if !doc.tags.is_empty() {
                            println!("tags:        {}", doc.tags.join(", "));
                        }
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            } else {
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&doc),
                    OutputFormat::Text => print_raw_bytes(doc.content.as_bytes()),
                    OutputFormat::Raw => unreachable!(),
                }
            }
        }
        NoteCommand::Write {
            path,
            source,
            file,
            content,
            create_parents: _,
            no_recovery: _,
            if_match,
            if_not_exists,
            on_conflict,
            lock_id,
            print_revision,
        } => {
            reject_raw(ctx.format(), "note write")?;
            if if_match.is_some() && if_not_exists {
                return Err(CliError::usage(
                    "'--if-match' and '--if-not-exists' are mutually exclusive.",
                ));
            }
            let vp = parse_vault_path(&path)?;
            let body = read_note_payload(
                source.as_deref(),
                file.as_deref(),
                content.as_deref(),
                false,
            )?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;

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

            let result = backend
                .save_note(SaveNoteRequest {
                    path: Some(vp),
                    content: body,
                    expected_revision,
                    on_conflict: policy,
                    mutation_id: None,
                    lock_id,
                })
                .await?;
            if print_revision {
                println!("{}", result.revision);
                return Ok(());
            }
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&result),
                OutputFormat::Text => {
                    if let Some(ref orig) = result.conflict_copy_of {
                        println!(
                            "Saved conflict copy '{}' (of '{}', revision={}).",
                            result.path, orig, result.revision
                        );
                    } else {
                        println!("{} ({})", result.path, result.revision);
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        NoteCommand::Patch {
            path,
            edits,
            edits_json,
            three_way,
            base_revision,
            if_match,
            lock_id,
            origin_hint,
            strict,
            print_revision,
        } => {
            reject_raw(ctx.format(), "note patch")?;
            let vp = parse_vault_path(&path)?;

            let mut mode_count = 0u8;
            if !edits.is_empty() {
                mode_count += 1;
            }
            if edits_json.is_some() {
                mode_count += 1;
            }
            if three_way.is_some() {
                mode_count += 1;
            }
            if mode_count != 1 {
                return Err(CliError::usage(
                    "Specify exactly one of '--edit', '--edits-json', or '--three-way'.",
                ));
            }

            let parsed_edits = if !edits.is_empty() {
                let mut list = Vec::with_capacity(edits.len());
                for raw in &edits {
                    list.push(parse_byte_range_edit(raw)?);
                }
                Some(list)
            } else if let Some(ref src) = edits_json {
                let list: Vec<ByteRangeEdit> = read_json_source(src)?;
                Some(list)
            } else {
                None
            };

            let three_way_text = match three_way {
                Some(ref src) => {
                    let bytes = read_raw_bytes_from_source(src)?;
                    Some(read_exact_utf8_note_bytes(bytes)?)
                }
                None => None,
            };

            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let base_rev = match base_revision.or(if_match) {
                Some(r) => Revision::from_etag(&r),
                None => {
                    let current = backend.read_note(&vp).await?;
                    current.revision
                }
            };

            let resp = backend
                .patch_note(NotePatchRequest {
                    path: Some(vp),
                    base_revision: base_rev,
                    edits: parsed_edits,
                    three_way_text,
                    mutation_id: None,
                    origin_hint,
                    lock_id,
                    strict,
                })
                .await?;
            if print_revision {
                println!("{}", resp.revision);
                return Ok(());
            }
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&resp),
                OutputFormat::Text => {
                    println!(
                        "{} (revision={}, applied_edits={}, merged_into_collab={})",
                        resp.path, resp.revision, resp.applied_edits, resp.merged_into_collab
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        NoteCommand::Append {
            path,
            source,
            content,
            file,
            separator,
            no_separator,
            create,
            max_retries,
            lock_id,
            print_revision,
        } => {
            reject_raw(ctx.format(), "note append")?;
            let vp = parse_vault_path(&path)?;
            let addition = read_note_payload(
                source.as_deref(),
                file.as_deref(),
                content.as_deref(),
                false,
            )?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;

            let sep = if no_separator {
                String::new()
            } else {
                unescape_separator(&separator)
            };

            let mut attempt = 0u32;
            let result = loop {
                attempt += 1;
                match backend.read_note(&vp).await {
                    Ok(doc) => {
                        let mut combined = doc.content;
                        if !combined.is_empty() && !sep.is_empty() && !combined.ends_with(&sep) {
                            combined.push_str(&sep);
                        }
                        combined.push_str(&addition);
                        match backend
                            .save_note(SaveNoteRequest {
                                path: Some(vp.clone()),
                                content: combined,
                                expected_revision: Some(doc.revision),
                                on_conflict: ConflictResolution::Fail,
                                mutation_id: None,
                                lock_id: lock_id.clone(),
                            })
                            .await
                        {
                            Ok(saved) => break saved,
                            Err(err) if err.is_revision_mismatch() && attempt <= max_retries => {
                                continue;
                            }
                            Err(err) => return Err(err.into()),
                        }
                    }
                    Err(err) if err.is_not_found() && create => {
                        match backend
                            .save_note(SaveNoteRequest {
                                path: Some(vp.clone()),
                                content: addition.clone(),
                                expected_revision: None,
                                on_conflict: ConflictResolution::Fail,
                                mutation_id: None,
                                lock_id: lock_id.clone(),
                            })
                            .await
                        {
                            Ok(saved) => break saved,
                            Err(e) if e.is_revision_mismatch() && attempt <= max_retries => {
                                continue;
                            }
                            Err(e) => return Err(e.into()),
                        }
                    }
                    Err(err) => return Err(err.into()),
                }
            };

            if print_revision {
                println!("{}", result.revision);
                return Ok(());
            }
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&result),
                OutputFormat::Text => {
                    println!("{} ({})", result.path, result.revision);
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        NoteCommand::Edit {
            path,
            editor,
            create,
            merge,
            on_conflict,
            lock_id,
            origin_hint,
        } => {
            reject_raw(ctx.format(), "note edit")?;
            let vp = parse_vault_path(&path)?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            run_note_edit(
                ctx,
                backend.as_ref(),
                &vp,
                editor.as_deref(),
                create,
                merge,
                on_conflict.map(Into::into),
                lock_id.as_deref(),
                origin_hint.as_deref(),
            )
            .await
        }
        NoteCommand::Duplicate { path, to } => {
            reject_raw(ctx.format(), "note duplicate")?;
            let vp = parse_vault_path(&path)?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let created_path = if let Some(ref target) = to {
                let target_vp = parse_vault_path(target)?;
                let doc = backend.read_note(&vp).await?;
                let saved = backend
                    .save_note(SaveNoteRequest {
                        path: Some(target_vp),
                        content: doc.content,
                        expected_revision: None,
                        on_conflict: ConflictResolution::Fail,
                        mutation_id: None,
                        lock_id: None,
                    })
                    .await?;
                saved.path
            } else {
                backend.duplicate_note(&vp).await?
            };
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => {
                    print_json(&json!({ "from": vp, "path": created_path }))
                }
                OutputFormat::Text => {
                    println!("{created_path}");
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        NoteCommand::ImportHtml {
            path,
            html_source,
            source_url,
            include_source_frontmatter: _,
            if_match: _,
            on_conflict: _,
        } => {
            reject_raw(ctx.format(), "note import-html")?;
            let vp = parse_vault_path(&path)?;
            let html_bytes = read_raw_bytes_from_source(&html_source)?;
            let html = read_exact_utf8_note_bytes(html_bytes)?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let folder = vp.parent().filter(|p| !p.is_root());
            let title = vp
                .file_name()
                .map(|n| n.strip_suffix(".md").unwrap_or(n).to_owned());
            let doc = backend
                .import_html(ImportHtmlRequest {
                    html,
                    folder,
                    title,
                    source_url,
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
        NoteCommand::Outline { path } => {
            reject_raw(ctx.format(), "note outline")?;
            let vp = parse_vault_path(&path)?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let outline = backend.note_outline(&vp).await?;
            match ctx.format() {
                OutputFormat::Json => print_json(&outline),
                OutputFormat::Ndjson => print_ndjson_items(&outline.headings),
                OutputFormat::Text => {
                    for h in &outline.headings {
                        let hashes = "#".repeat(h.level.max(1) as usize);
                        let line = h.line.map(|l| format!(" (line {l})")).unwrap_or_default();
                        println!("{hashes} {}{line}", h.title);
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        NoteCommand::Blocks { path, fragment } => {
            reject_raw(ctx.format(), "note blocks")?;
            let vp = parse_vault_path(&path)?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let blocks = backend.note_blocks(&vp, fragment.as_deref()).await?;
            match ctx.format() {
                OutputFormat::Json => print_json(&blocks),
                OutputFormat::Ndjson => print_ndjson_items(&blocks.blocks),
                OutputFormat::Text => {
                    if let Some(ref m) = blocks.matched_fragment {
                        println!(
                            "matched: {} ({:?}, line {}, bytes {}..{})",
                            m.fragment, m.kind, m.line, m.start, m.end
                        );
                    }
                    let rows: Vec<Vec<String>> = blocks
                        .blocks
                        .iter()
                        .map(|b| {
                            vec![
                                b.id.clone().unwrap_or_else(|| "-".into()),
                                format!("{}..{}", b.start, b.end),
                                b.label.clone(),
                            ]
                        })
                        .collect();
                    if !rows.is_empty() {
                        print_table(&["ID", "BYTES", "LABEL"], &rows)?;
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        NoteCommand::Links { path } => {
            reject_raw(ctx.format(), "note links")?;
            let vp = parse_vault_path(&path)?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let links = backend.note_links(&vp).await?;
            match ctx.format() {
                OutputFormat::Json => print_json(&links),
                OutputFormat::Ndjson => print_ndjson_items(&links.links),
                OutputFormat::Text => {
                    if links.links.is_empty() {
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = links
                        .links
                        .iter()
                        .map(|l| {
                            vec![
                                l.line.to_string(),
                                l.target.clone(),
                                l.resolved_path
                                    .as_ref()
                                    .map_or_else(|| "<unresolved>".into(), ToString::to_string),
                                format!("{:?}", l.kind),
                            ]
                        })
                        .collect();
                    print_table(&["LINE", "TARGET", "RESOLVED", "KIND"], &rows)
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        NoteCommand::Backlinks { path } => {
            reject_raw(ctx.format(), "note backlinks")?;
            let vp = parse_vault_path(&path)?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let backlinks = backend.note_backlinks(&vp).await?;
            match ctx.format() {
                OutputFormat::Json => print_json(&backlinks),
                OutputFormat::Ndjson => print_ndjson_items(&backlinks.backlinks),
                OutputFormat::Text => {
                    if backlinks.backlinks.is_empty() {
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = backlinks
                        .backlinks
                        .iter()
                        .map(|b| {
                            vec![
                                b.path.to_string(),
                                b.line.to_string(),
                                format!("{}{}{}", b.before, b.link, b.after),
                            ]
                        })
                        .collect();
                    print_table(&["PATH", "LINE", "CONTEXT"], &rows)
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        NoteCommand::Prop { command } => run_prop(ctx, command).await,
    }
}

async fn run_prop(ctx: &CliContext, cmd: PropCommand) -> CliResult {
    reject_raw(ctx.format(), "note prop")?;
    match cmd {
        PropCommand::Get { path, key } => {
            let vp = parse_vault_path(&path)?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let props = backend.note_properties(&vp).await?;
            if let Some(ref k) = key {
                let val = props.properties.get(k).ok_or_else(|| {
                    CliError::not_found(format!("Property '{k}' not found in '{vp}'."))
                })?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&json!({
                        "path": props.path,
                        "revision": props.revision,
                        "key": k,
                        "value": val,
                    })),
                    OutputFormat::Text => {
                        match val {
                            serde_json::Value::String(s) => println!("{s}"),
                            other => println!("{other}"),
                        }
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            } else {
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&props),
                    OutputFormat::Text => {
                        if props.properties.is_empty() {
                            return Ok(());
                        }
                        let rows: Vec<Vec<String>> = props
                            .properties
                            .iter()
                            .map(|(k, v)| {
                                let rendered = match v {
                                    serde_json::Value::String(s) => s.clone(),
                                    other => other.to_string(),
                                };
                                vec![k.clone(), rendered]
                            })
                            .collect();
                        print_table(&["KEY", "VALUE"], &rows)
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
        }
        PropCommand::Set {
            path,
            key,
            value,
            value_type,
            if_match,
            lock_id: _,
        } => {
            let vp = parse_vault_path(&path)?;
            let parsed_val = parse_property_value(&value, value_type)?;
            let expected = if_match.as_deref().map(Revision::from_etag);
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let updated = backend
                .patch_note_property(&vp, &key, parsed_val, expected.as_ref())
                .await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&updated),
                OutputFormat::Text => {
                    println!(
                        "Updated property '{}' on '{}' ({}).",
                        key, updated.path, updated.revision
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        PropCommand::Rm {
            path,
            key,
            if_match,
            lock_id: _,
        } => {
            let vp = parse_vault_path(&path)?;
            let expected = if_match.as_deref().map(Revision::from_etag);
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let updated = backend
                .delete_note_property(&vp, &key, expected.as_ref())
                .await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&updated),
                OutputFormat::Text => {
                    println!(
                        "Removed property '{}' from '{}' ({}).",
                        key, updated.path, updated.revision
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_note_edit(
    ctx: &CliContext,
    backend: &dyn VaultBackend,
    vp: &VaultPath,
    editor_override: Option<&str>,
    create: bool,
    merge: Option<MergeModeArg>,
    on_conflict: Option<ConflictResolution>,
    lock_id: Option<&str>,
    origin_hint: Option<&str>,
) -> CliResult {
    let caps = &backend.identity().capabilities;
    let merge_mode = match merge {
        Some(MergeModeArg::Crdt) => {
            if !caps.realtime_collab {
                return Err(CliError::capability_unsupported(
                    "'--merge crdt' requires a backend with realtime_collab enabled.",
                ));
            }
            MergeModeArg::Crdt
        }
        Some(MergeModeArg::Cas) => MergeModeArg::Cas,
        None => MergeModeArg::Cas,
    };

    // 1. Read baseline
    let (baseline, base_rev, is_new) = match backend.read_note(vp).await {
        Ok(doc) => (doc.content, Some(doc.revision), false),
        Err(err) if err.is_not_found() && create => (String::new(), None, true),
        Err(err) => return Err(err.into()),
    };

    // 2. Stage 0600 temp file preserving suffix for editor filetype detection
    let stem = vp.file_name().unwrap_or("note.md");
    let mut temp = tempfile::Builder::new()
        .prefix("rustidian-edit-")
        .suffix(&format!("-{stem}"))
        .tempfile()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o600))?;
    }
    temp.write_all(baseline.as_bytes())?;
    temp.flush()?;
    let mut temp_path_opt = Some(temp.into_temp_path());
    let staged_path = temp_path_opt.as_ref().unwrap().to_path_buf();

    // 3. Launch editor
    let editor_cmd = editor_override
        .map(ToOwned::to_owned)
        .or_else(|| env::var("VISUAL").ok().filter(|v| !v.trim().is_empty()))
        .or_else(|| env::var("EDITOR").ok().filter(|v| !v.trim().is_empty()))
        .unwrap_or_else(|| "vi".into());

    loop {
        launch_editor(&editor_cmd, &staged_path)?;

        let edited_bytes = fs::read(&staged_path)?;
        let edited = read_exact_utf8_note_bytes(edited_bytes)?;

        // 4. No-op detection
        if edited == baseline && !is_new {
            let _ = fs::remove_file(&staged_path);
            if !ctx.config.quiet && !ctx.json_mode() {
                eprintln!("No changes made; skipping save.");
            }
            if ctx.json_mode() {
                print_json(&json!({ "path": vp, "changed": false, "revision": base_rev }))?;
            }
            return Ok(());
        }

        // 5. Commit (CAS vs CRDT)
        if matches!(merge_mode, MergeModeArg::Crdt)
            && let Some(ref rev) = base_rev
        {
            let resp = backend
                .patch_note(NotePatchRequest {
                    path: Some(vp.clone()),
                    base_revision: rev.clone(),
                    edits: None,
                    three_way_text: Some(edited),
                    mutation_id: None,
                    origin_hint: origin_hint.map(ToOwned::to_owned),
                    lock_id: lock_id.map(ToOwned::to_owned),
                    strict: false,
                })
                .await?;
            let _ = fs::remove_file(&staged_path);
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&resp),
                OutputFormat::Text => {
                    println!(
                        "{} (revision={}, merged_into_collab={})",
                        resp.path, resp.revision, resp.merged_into_collab
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }?;
            return Ok(());
        }

        let policy = on_conflict.unwrap_or(ConflictResolution::Fail);
        match backend
            .save_note(SaveNoteRequest {
                path: Some(vp.clone()),
                content: edited.clone(),
                expected_revision: base_rev.clone(),
                on_conflict: policy,
                mutation_id: None,
                lock_id: lock_id.map(ToOwned::to_owned),
            })
            .await
        {
            Ok(saved) => {
                let _ = fs::remove_file(&staged_path);
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&saved),
                    OutputFormat::Text => {
                        println!("{} ({})", saved.path, saved.revision);
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }?;
                return Ok(());
            }
            Err(err) if err.is_revision_mismatch() && on_conflict.is_none() => {
                // Keep staged temp file on disk until resolved or aborted.
                let kept = if let Some(tp) = temp_path_opt.take() {
                    tp.keep().map_err(|e| {
                        CliError::internal(format!("Failed to preserve temp file: {e}"))
                    })?
                } else {
                    staged_path.clone()
                };

                if !std::io::stderr().is_terminal() {
                    let cli_err = CliError::from(err).with_hint(format!(
                        "Your edited buffer was preserved at '{}'.",
                        kept.display()
                    ));
                    return Err(cli_err);
                }

                if let Some(p) = err.problem() {
                    eprintln!(
                        "Conflict (412 revision_mismatch): current_revision={:?}, active_collab_session={:?}, active_editors_count={:?}",
                        p.current_revision, p.active_collab_session, p.active_editors_count
                    );
                }
                let prompt = if caps.realtime_collab && base_rev.is_some() {
                    "Resolve conflict: [m] CRDT merge, [c] conflict copy, [o] overwrite, [e] re-open editor, [a] abort: "
                } else {
                    "Resolve conflict: [c] conflict copy, [o] overwrite, [e] re-open editor, [a] abort: "
                };
                let choice = read_tty_line(prompt)?.trim().to_ascii_lowercase();
                match choice.as_str() {
                    "m" if caps.realtime_collab && base_rev.is_some() => {
                        let resp = backend
                            .patch_note(NotePatchRequest {
                                path: Some(vp.clone()),
                                base_revision: base_rev.clone().unwrap(),
                                edits: None,
                                three_way_text: Some(edited),
                                mutation_id: None,
                                origin_hint: origin_hint.map(ToOwned::to_owned),
                                lock_id: lock_id.map(ToOwned::to_owned),
                                strict: false,
                            })
                            .await?;
                        let _ = fs::remove_file(&kept);
                        println!(
                            "{} (revision={}, merged_into_collab={})",
                            resp.path, resp.revision, resp.merged_into_collab
                        );
                        return Ok(());
                    }
                    "c" => {
                        let saved = backend
                            .save_note(SaveNoteRequest {
                                path: Some(vp.clone()),
                                content: edited,
                                expected_revision: base_rev.clone(),
                                on_conflict: ConflictResolution::Copy,
                                mutation_id: None,
                                lock_id: lock_id.map(ToOwned::to_owned),
                            })
                            .await?;
                        let _ = fs::remove_file(&kept);
                        println!("Saved conflict copy '{}' ({}).", saved.path, saved.revision);
                        return Ok(());
                    }
                    "o" => {
                        let saved = backend
                            .save_note(SaveNoteRequest {
                                path: Some(vp.clone()),
                                content: edited,
                                expected_revision: base_rev.clone(),
                                on_conflict: ConflictResolution::Overwrite,
                                mutation_id: None,
                                lock_id: lock_id.map(ToOwned::to_owned),
                            })
                            .await?;
                        let _ = fs::remove_file(&kept);
                        println!("Overwrote '{}' ({}).", saved.path, saved.revision);
                        return Ok(());
                    }
                    "e" => {
                        // Re-enter loop with kept path.
                        let _ = &kept;
                        continue;
                    }
                    _ => {
                        return Err(CliError::from_problem(
                            rustidian_protocol::ProblemDetails::new(
                                ProblemCode::RevisionMismatch,
                                "Aborted on conflict.",
                            ),
                        )
                        .with_hint(format!("Edited buffer preserved at '{}'.", kept.display())));
                    }
                }
            }
            Err(err) => {
                let kept = temp_path_opt
                    .take()
                    .and_then(|tp| tp.keep().ok())
                    .unwrap_or_else(|| staged_path.clone());
                let cli_err = CliError::from(err).with_hint(format!(
                    "Your edited buffer was preserved at '{}'.",
                    kept.display()
                ));
                return Err(cli_err);
            }
        }
    }
}

fn launch_editor(editor_cmd: &str, file_path: &Path) -> CliResult<()> {
    let mut parts = editor_cmd.split_whitespace();
    let Some(program) = parts.next() else {
        return Err(CliError::usage("Editor command is empty."));
    };
    let status = ProcessCommand::new(program)
        .args(parts)
        .arg(file_path)
        .status()
        .map_err(|e| {
            CliError::internal(format!(
                "Failed to launch editor '{editor_cmd}': {e}. Temp file preserved at '{}'.",
                file_path.display()
            ))
        })?;
    if !status.success() {
        return Err(CliError::internal(format!(
            "Editor exited with status {status}. Temp file preserved at '{}'.",
            file_path.display()
        )));
    }
    Ok(())
}

fn parse_byte_range_edit(raw: &str) -> CliResult<ByteRangeEdit> {
    let mut parts = raw.splitn(3, ':');
    let start_str = parts.next().ok_or_else(|| {
        CliError::usage(format!(
            "Invalid --edit '{raw}'. Expected <start>:<end>:<replacement>."
        ))
    })?;
    let end_str = parts.next().ok_or_else(|| {
        CliError::usage(format!(
            "Invalid --edit '{raw}'. Expected <start>:<end>:<replacement>."
        ))
    })?;
    let replacement = parts.next().ok_or_else(|| {
        CliError::usage(format!(
            "Invalid --edit '{raw}'. Expected <start>:<end>:<replacement>."
        ))
    })?;

    let start_byte: usize = start_str
        .parse()
        .map_err(|_| CliError::usage(format!("Invalid start byte in --edit '{raw}'.")))?;
    let end_byte: usize = end_str
        .parse()
        .map_err(|_| CliError::usage(format!("Invalid end byte in --edit '{raw}'.")))?;
    if end_byte < start_byte {
        return Err(CliError::usage(format!(
            "Invalid --edit '{raw}': end_byte ({end_byte}) < start_byte ({start_byte})."
        )));
    }
    Ok(ByteRangeEdit {
        start_byte,
        end_byte,
        replacement: replacement.to_owned(),
    })
}

fn parse_property_value(raw: &str, ty: PropTypeArg) -> CliResult<serde_json::Value> {
    match ty {
        PropTypeArg::String => Ok(serde_json::Value::String(raw.to_owned())),
        PropTypeArg::Bool => match raw.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Ok(serde_json::Value::Bool(true)),
            "false" | "0" | "no" => Ok(serde_json::Value::Bool(false)),
            _ => Err(CliError::usage(format!("Invalid boolean value '{raw}'."))),
        },
        PropTypeArg::Number => {
            if let Ok(i) = raw.trim().parse::<i64>() {
                Ok(serde_json::Value::Number(i.into()))
            } else if let Ok(f) = raw.trim().parse::<f64>()
                && let Some(num) = serde_json::Number::from_f64(f)
            {
                Ok(serde_json::Value::Number(num))
            } else {
                Err(CliError::usage(format!("Invalid number value '{raw}'.")))
            }
        }
        PropTypeArg::List => {
            if let Ok(serde_json::Value::Array(arr)) =
                serde_json::from_str::<serde_json::Value>(raw)
            {
                Ok(serde_json::Value::Array(arr))
            } else {
                let items: Vec<serde_json::Value> = raw
                    .split(',')
                    .map(|s| serde_json::Value::String(s.trim().to_owned()))
                    .filter(|v| !v.as_str().unwrap_or("").is_empty())
                    .collect();
                Ok(serde_json::Value::Array(items))
            }
        }
        PropTypeArg::Json => serde_json::from_str(raw)
            .map_err(|e| CliError::usage(format!("Invalid JSON property value: {e}"))),
        PropTypeArg::Auto => {
            if raw == "true" {
                Ok(serde_json::Value::Bool(true))
            } else if raw == "false" {
                Ok(serde_json::Value::Bool(false))
            } else if raw == "null" {
                Ok(serde_json::Value::Null)
            } else if let Ok(i) = raw.parse::<i64>() {
                Ok(serde_json::Value::Number(i.into()))
            } else if let Ok(f) = raw.parse::<f64>()
                && raw.contains('.')
                && let Some(num) = serde_json::Number::from_f64(f)
            {
                Ok(serde_json::Value::Number(num))
            } else if (raw.starts_with('[') && raw.ends_with(']'))
                || (raw.starts_with('{') && raw.ends_with('}'))
            {
                serde_json::from_str(raw).or_else(|_| Ok(serde_json::Value::String(raw.to_owned())))
            } else {
                Ok(serde_json::Value::String(raw.to_owned()))
            }
        }
    }
}

fn slice_note_doc_utf8(doc: &mut NoteDocumentDto, offset: Option<u64>, limit: Option<u64>) {
    let total = doc.content.len();
    let mut start = (offset.unwrap_or(0) as usize).min(total);
    while start < total && !doc.content.is_char_boundary(start) {
        start += 1;
    }
    let mut end = match limit {
        Some(l) => start.saturating_add(l as usize).min(total),
        None => total,
    };
    while end > start && !doc.content.is_char_boundary(end) {
        end -= 1;
    }
    doc.content = doc.content[start..end].to_owned();
    doc.offset = start as u64;
    doc.bytes = doc.content.len() as u64;
    doc.total_bytes = total as u64;
    doc.truncated = end < total;
    doc.next_offset = if end < total { Some(end as u64) } else { None };
}

fn unescape_separator(raw: &str) -> String {
    raw.replace("\\n", "\n")
        .replace("\\r", "\r")
        .replace("\\t", "\t")
}
