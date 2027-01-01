//! `recovery` commands: files, versions, show, diff, restore, and clear.

use crate::{
    cli::RecoveryCommand,
    context::{CliContext, parse_vault_path},
    error::CliResult,
    output::{
        OutputFormat, print_diff_lines, print_json, print_ndjson_items, print_raw_bytes,
        print_table, reject_raw,
    },
};
use rustidian_protocol::{ConflictResolution, RecoveryRestoreRequest, SaveNoteRequest};
use serde_json::json;

pub async fn run(ctx: &CliContext, cmd: RecoveryCommand) -> CliResult {
    match cmd {
        RecoveryCommand::Files {
            prefix,
            limit,
            cursor: _,
        } => {
            reject_raw(ctx.format(), "recovery files")?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let mut files = backend.history().list_files().await?;
            if let Some(ref p) = prefix {
                let norm = p.trim_matches('/');
                if !norm.is_empty() {
                    let slash = format!("{norm}/");
                    files
                        .retain(|f| f.path.as_str() == norm || f.path.as_str().starts_with(&slash));
                }
            }
            if let Some(lim) = limit {
                files.truncate(lim);
            }
            match ctx.format() {
                OutputFormat::Json => print_json(&json!({ "items": files })),
                OutputFormat::Ndjson => print_ndjson_items(&files),
                OutputFormat::Text => {
                    if files.is_empty() {
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = files
                        .iter()
                        .map(|f| {
                            vec![
                                f.path.to_string(),
                                f.version_count.to_string(),
                                f.latest_version_id
                                    .map_or_else(|| "-".into(), |v| v.to_string()),
                                f.total_bytes.to_string(),
                            ]
                        })
                        .collect();
                    print_table(&["PATH", "VERSIONS", "LATEST_ID", "TOTAL_BYTES"], &rows)
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        RecoveryCommand::Versions {
            path,
            limit,
            cursor: _,
        } => {
            reject_raw(ctx.format(), "recovery versions")?;
            let vp = parse_vault_path(&path)?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let mut versions = backend.history().list_versions(&vp).await?;
            if let Some(lim) = limit {
                versions.truncate(lim);
            }
            match ctx.format() {
                OutputFormat::Json => print_json(&json!({ "path": vp, "items": versions })),
                OutputFormat::Ndjson => print_ndjson_items(&versions),
                OutputFormat::Text => {
                    if versions.is_empty() {
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = versions
                        .iter()
                        .map(|v| {
                            vec![
                                v.id.to_string(),
                                v.timestamp_ms.to_string(),
                                v.bytes.to_string(),
                            ]
                        })
                        .collect();
                    print_table(&["VERSION_ID", "TIMESTAMP_MS", "BYTES"], &rows)
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        RecoveryCommand::Show {
            path,
            version_id,
            raw,
        } => {
            let vp = parse_vault_path(&path)?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let ver = backend.history().read_version(&vp, version_id).await?;
            if raw || ctx.format() == OutputFormat::Raw {
                return print_raw_bytes(ver.content.as_bytes());
            }
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&ver),
                OutputFormat::Text => print_raw_bytes(ver.content.as_bytes()),
                OutputFormat::Raw => unreachable!(),
            }
        }
        RecoveryCommand::Diff {
            path,
            version_id,
            against,
        } => {
            reject_raw(ctx.format(), "recovery diff")?;
            let vp = parse_vault_path(&path)?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let diff = backend
                .history()
                .diff_version(&vp, version_id, against.as_deref())
                .await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&diff),
                OutputFormat::Text => print_diff_lines(&diff.lines),
                OutputFormat::Raw => unreachable!(),
            }
        }
        RecoveryCommand::Restore {
            path,
            version_id,
            target_path,
            on_conflict,
        } => {
            reject_raw(ctx.format(), "recovery restore")?;
            let vp = parse_vault_path(&path)?;
            let policy = on_conflict
                .map(Into::into)
                .unwrap_or(ConflictResolution::Overwrite);
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;

            if let Some(ref target) = target_path {
                let target_vp = parse_vault_path(target)?;
                if target_vp != vp {
                    let ver = backend.history().read_version(&vp, version_id).await?;
                    let saved = backend
                        .save_note(SaveNoteRequest {
                            path: Some(target_vp),
                            content: ver.content,
                            expected_revision: None,
                            on_conflict: policy,
                            mutation_id: None,
                            lock_id: None,
                        })
                        .await?;
                    return match ctx.format() {
                        OutputFormat::Json | OutputFormat::Ndjson => print_json(&saved),
                        OutputFormat::Text => {
                            println!(
                                "Restored version {} to '{}' ({}).",
                                version_id, saved.path, saved.revision
                            );
                            Ok(())
                        }
                        OutputFormat::Raw => unreachable!(),
                    };
                }
            }

            let doc = backend
                .history()
                .restore_version(RecoveryRestoreRequest {
                    path: vp,
                    version_id,
                    on_conflict: policy,
                })
                .await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&doc),
                OutputFormat::Text => {
                    println!(
                        "Restored version {} to '{}' ({}).",
                        version_id, doc.path, doc.revision
                    );
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        RecoveryCommand::Clear => {
            reject_raw(ctx.format(), "recovery clear")?;
            let (_conn, vid, backend) = ctx.open_active_vault(None).await?;
            ctx.confirm_destructive(&format!(
                "Permanently clear all File Recovery history for vault '{vid}'?"
            ))?;
            backend.history().clear().await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => {
                    print_json(&json!({ "vault_id": vid, "cleared": true }))
                }
                OutputFormat::Text => {
                    println!("Cleared File Recovery history for vault '{vid}'.");
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}
