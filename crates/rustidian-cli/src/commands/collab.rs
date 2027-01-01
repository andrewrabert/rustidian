//! `collab` and `lock` commands (capability-gated: exit `7` on Mode 1 Local Embedded).

use crate::{
    cli::{CollabCommand, LockCommand, PresenceCommand},
    context::{CliContext, parse_folder_path, parse_vault_path, read_raw_bytes_from_source},
    error::{CliError, CliResult},
    output::{
        OutputFormat, print_json, print_ndjson_items, print_ndjson_line, print_table, reject_raw,
    },
};
use rustidian_protocol::{
    AcquireLockRequest, CollabClientKind, CollabEvent, CollabMode, CollabSyncRequest,
    SetPresenceRequest,
};
use serde_json::json;
use std::io::IsTerminal;

pub async fn run_collab(ctx: &CliContext, cmd: CollabCommand) -> CliResult {
    reject_raw(ctx.format(), "collab")?;
    let (_conn, vid, backend) = ctx.open_active_vault(None).await?;
    let Some(collab) = backend.collab() else {
        return Err(CliError::capability_unsupported(
            "Collaborative editing is not supported on this backend (realtime_collab=false).",
        ));
    };

    match cmd {
        CollabCommand::Sessions => {
            let sessions = collab.list_sessions().await?;
            match ctx.format() {
                OutputFormat::Json => print_json(&json!({
                    "vault_id": vid,
                    "sessions": sessions,
                })),
                OutputFormat::Ndjson => print_ndjson_items(&sessions),
                OutputFormat::Text => {
                    if sessions.is_empty() {
                        println!("No active collaborative sessions.");
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = sessions
                        .iter()
                        .map(|s| {
                            vec![
                                s.doc_id.clone(),
                                s.path.to_string(),
                                format!("{:?}", s.doc_kind),
                                s.editors_count.to_string(),
                                s.observers_count.to_string(),
                                s.dirty_unflushed.to_string(),
                            ]
                        })
                        .collect();
                    print_table(
                        &["DOC_ID", "PATH", "KIND", "EDITORS", "OBSERVERS", "DIRTY"],
                        &rows,
                    )
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        CollabCommand::Status { path } => {
            let vp = parse_vault_path(&path)?;
            let status = collab.note_status(&vp).await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&status),
                OutputFormat::Text => {
                    println!("path:            {}", status.path);
                    println!("active:          {}", status.active);
                    if let Some(ref did) = status.doc_id {
                        println!("doc_id:          {did}");
                    }
                    println!("doc_kind:        {:?}", status.doc_kind);
                    println!("revision:        {}", status.revision);
                    println!("editors_count:   {}", status.editors_count);
                    println!("observers_count: {}", status.observers_count);
                    println!("dirty_unflushed: {}", status.dirty_unflushed);
                    if let Some(ref lock) = status.active_lock {
                        println!(
                            "active_lock:     {} (owner={}, expires={})",
                            lock.lock_id, lock.owner_display_name, lock.expires_at
                        );
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        CollabCommand::Sync {
            path,
            state_vector,
            compaction_epoch,
            updates,
            client_seq,
            flush,
            lock_id,
        } => {
            let vp = parse_vault_path(&path)?;
            let mut updates_b64 = Vec::new();
            for u in &updates {
                if u == "-" {
                    let raw = String::from_utf8(read_raw_bytes_from_source("-")?)
                        .map_err(|e| CliError::usage(format!("Invalid UTF-8 on stdin: {e}")))?;
                    for line in raw.lines() {
                        let t = line.trim();
                        if !t.is_empty() {
                            updates_b64.push(t.to_owned());
                        }
                    }
                } else if std::path::Path::new(u).is_file() {
                    let raw = std::fs::read_to_string(u)?;
                    for line in raw.lines() {
                        let t = line.trim();
                        if !t.is_empty() {
                            updates_b64.push(t.to_owned());
                        }
                    }
                } else {
                    updates_b64.push(u.clone());
                }
            }
            let resp = collab
                .sync_note_http(
                    &vp,
                    CollabSyncRequest {
                        state_vector_b64: state_vector,
                        compaction_epoch,
                        updates_b64,
                        client_seq,
                        mutation_id: None,
                        flush,
                        lock_id,
                    },
                )
                .await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&resp),
                OutputFormat::Text => {
                    println!(
                        "doc_id={} epoch={} revision={} reset_required={} editors={}",
                        resp.doc_id,
                        resp.compaction_epoch,
                        resp.revision,
                        resp.reset_required,
                        resp.active_editors_count
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        CollabCommand::Flush {
            path,
            capture_recovery,
        } => {
            let vp = parse_vault_path(&path)?;
            let resp = collab.flush_note(&vp, capture_recovery).await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&resp),
                OutputFormat::Text => {
                    println!(
                        "{} (flushed={}, revision={}, bytes={}{})",
                        resp.path,
                        resp.flushed,
                        resp.revision,
                        resp.bytes,
                        resp.recovery_version_id
                            .map(|id| format!(", recovery_version_id={id}"))
                            .unwrap_or_default()
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        CollabCommand::Watch { path, events } => {
            let target_path = match path {
                Some(ref p) => parse_vault_path(p)?,
                None => {
                    let sessions = collab.list_sessions().await?;
                    let Some(first) = sessions.first() else {
                        return Err(CliError::not_found(
                            "No active collaborative session found; pass <path> explicitly.",
                        ));
                    };
                    first.path.clone()
                }
            };

            let handle = collab.open_doc(&target_path, CollabMode::Read).await?;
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
                        handle.close();
                        return Err(CliError::interrupted());
                    }
                    _ = tokio::time::sleep(std::time::Duration::from_millis(25)) => {
                        while let Some(ev) = handle.try_recv_event() {
                            let (ev_type, value) = serialize_collab_event(handle.doc_id(), &ev);
                            if !events.is_empty() && !events.iter().any(|f| f == ev_type) {
                                continue;
                            }
                            if emit_ndjson {
                                print_ndjson_line(&value)?;
                            } else {
                                println!("[{}] {}", ev_type, value);
                            }
                            if matches!(ev, CollabEvent::Closed { .. }) {
                                handle.close();
                                return Ok(());
                            }
                        }
                    }
                }
            }
        }
        CollabCommand::Presence { command } => match command {
            PresenceCommand::Get { path } => {
                let vp = match path {
                    Some(ref p) => Some(parse_vault_path(p)?),
                    None => None,
                };
                let entries = collab.get_presence(vp.as_ref()).await?;
                match ctx.format() {
                    OutputFormat::Json => print_json(&json!({
                        "vault_id": vid,
                        "entries": entries,
                    })),
                    OutputFormat::Ndjson => print_ndjson_items(&entries),
                    OutputFormat::Text => {
                        if entries.is_empty() {
                            return Ok(());
                        }
                        let rows: Vec<Vec<String>> = entries
                            .iter()
                            .map(|e| {
                                vec![
                                    e.display_name.clone(),
                                    format!("{:?}", e.client_kind),
                                    e.path
                                        .as_ref()
                                        .map_or_else(|| "-".into(), ToString::to_string),
                                    e.mode.clone().unwrap_or_else(|| "-".into()),
                                    e.activity_label.clone().unwrap_or_else(|| "-".into()),
                                ]
                            })
                            .collect();
                        print_table(&["USER", "CLIENT", "PATH", "MODE", "ACTIVITY"], &rows)
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
            PresenceCommand::Set {
                path,
                clear,
                mode,
                cursor: _,
                section,
                activity,
                ttl,
            } => {
                if let Some(secs) = ttl
                    && !(5..=120).contains(&secs)
                {
                    return Err(CliError::usage("--ttl must be between 5 and 120 seconds."));
                }
                let vp = if clear {
                    None
                } else {
                    match path {
                        Some(ref p) => Some(parse_vault_path(p)?),
                        None => None,
                    }
                };
                collab
                    .set_presence(SetPresenceRequest {
                        path: vp.clone(),
                        mode: mode.clone(),
                        client_kind: Some(CollabClientKind::Cli),
                        activity_label: activity.clone(),
                        section: section.clone(),
                        ttl_seconds: ttl.or(Some(30)),
                    })
                    .await?;
                match ctx.format() {
                    OutputFormat::Json | OutputFormat::Ndjson => print_json(&json!({
                        "updated": true,
                        "path": vp,
                        "mode": mode,
                        "ttl_seconds": ttl.unwrap_or(30),
                    })),
                    OutputFormat::Text => {
                        println!("Presence updated.");
                        Ok(())
                    }
                    OutputFormat::Raw => unreachable!(),
                }
            }
        },
    }
}

pub async fn run_lock(ctx: &CliContext, cmd: LockCommand) -> CliResult {
    reject_raw(ctx.format(), "lock")?;
    let (_conn, vid, backend) = ctx.open_active_vault(None).await?;
    let Some(collab) = backend.collab() else {
        return Err(CliError::capability_unsupported(
            "Advisory lease locks are not supported on this backend (advisory_locks=false).",
        ));
    };

    match cmd {
        LockCommand::List { prefix } => {
            let vp = match prefix {
                Some(ref p) if !p.trim().is_empty() => {
                    Some(parse_folder_path(p.trim_matches('/'))?)
                }
                _ => None,
            };
            let locks = collab.list_locks(vp.as_ref()).await?;
            match ctx.format() {
                OutputFormat::Json => print_json(&json!({
                    "vault_id": vid,
                    "locks": locks,
                })),
                OutputFormat::Ndjson => print_ndjson_items(&locks),
                OutputFormat::Text => {
                    if locks.is_empty() {
                        println!("No active locks.");
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = locks
                        .iter()
                        .map(|l| {
                            vec![
                                l.lock_id.clone(),
                                l.path.to_string(),
                                l.owner_display_name.clone(),
                                l.expires_at.to_rfc3339(),
                                l.reason.clone().unwrap_or_else(|| "-".into()),
                            ]
                        })
                        .collect();
                    print_table(&["LOCK_ID", "PATH", "OWNER", "EXPIRES_AT", "REASON"], &rows)
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        LockCommand::Acquire {
            path,
            ttl,
            reason,
            lock_id,
            force,
        } => {
            if let Some(secs) = ttl
                && !(15..=600).contains(&secs)
            {
                return Err(CliError::usage("--ttl must be between 15 and 600 seconds."));
            }
            let vp = parse_vault_path(&path)?;
            let lock = collab
                .acquire_lock(
                    &vp,
                    AcquireLockRequest {
                        ttl_seconds: ttl.or(Some(120)),
                        reason,
                        lock_id,
                        force,
                    },
                )
                .await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&lock),
                OutputFormat::Text => {
                    println!(
                        "Acquired lock {} on '{}' (expires {}).",
                        lock.lock_id, lock.path, lock.expires_at
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        LockCommand::Release {
            path,
            lock_id,
            force,
        } => {
            let vp = parse_vault_path(&path)?;
            if force {
                ctx.confirm_destructive(&format!("Force-release advisory lock on '{vp}'?"))?;
            }
            collab.release_lock(&vp, lock_id.as_deref(), force).await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&json!({
                    "released": true,
                    "path": vp,
                    "force": force,
                })),
                OutputFormat::Text => {
                    println!("Released lock on '{vp}'.");
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}

fn serialize_collab_event(doc_id: &str, ev: &CollabEvent) -> (&'static str, serde_json::Value) {
    match ev {
        CollabEvent::TextChanged { origin, .. } => (
            "doc_update",
            json!({ "type": "doc_update", "doc_id": doc_id, "origin": origin }),
        ),
        CollabEvent::DrawingChanged { .. } => (
            "doc_update",
            json!({ "type": "doc_update", "doc_id": doc_id, "kind": "excalidraw" }),
        ),
        CollabEvent::CursorsChanged(cursors) => (
            "awareness_state",
            json!({ "type": "awareness_state", "doc_id": doc_id, "cursors": cursors }),
        ),
        CollabEvent::SyncStateChanged(state) => (
            "sync_state",
            json!({ "type": "sync_state", "doc_id": doc_id, "state": state }),
        ),
        CollabEvent::Materialized { revision } => (
            "materialized",
            json!({ "type": "materialized", "doc_id": doc_id, "revision": revision }),
        ),
        CollabEvent::Relocated {
            old_path,
            new_path,
            revision,
        } => (
            "doc_relocated",
            json!({
                "type": "doc_relocated",
                "doc_id": doc_id,
                "old_path": old_path,
                "new_path": new_path,
                "revision": revision,
            }),
        ),
        CollabEvent::Closed {
            reason,
            final_revision,
        } => (
            "doc_closed",
            json!({
                "type": "doc_closed",
                "doc_id": doc_id,
                "reason": reason,
                "final_revision": final_revision,
            }),
        ),
        CollabEvent::PermissionChanged { mode } => (
            "permission_changed",
            json!({ "type": "permission_changed", "doc_id": doc_id, "mode": mode }),
        ),
        CollabEvent::Error(problem) => (
            "error",
            json!({ "type": "error", "doc_id": doc_id, "problem": problem }),
        ),
    }
}
