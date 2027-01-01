//! Note-aid commands: `daily`, `periodic`, `unique`, `random`, `template`, and `home`.

use crate::{
    cli::{DailyCommand, HomeCommand, PeriodicArgs, RandomArgs, TemplateCommand, UniqueCommand},
    context::{
        CliContext, parse_vault_path, read_exact_utf8_note_bytes, read_raw_bytes_from_source,
    },
    error::{CliError, CliResult},
    output::{
        OutputFormat, print_json, print_ndjson_items, print_raw_bytes, print_table, reject_raw,
    },
};
use chrono::{DateTime, NaiveDate, Utc};
use rustidian_protocol::{
    HomeNoteTargetDto, NoteAidDocumentDto, PeriodicGranularity, UniqueNoteMode, UniqueNoteRequest,
    VaultId,
};
use serde_json::json;

pub async fn run_daily(ctx: &CliContext, cmd: DailyCommand) -> CliResult {
    match cmd {
        DailyCommand::Open {
            date,
            now,
            read,
            path_only,
            no_create: _,
        } => {
            let target_date = parse_optional_date(date.as_deref(), now.as_deref())?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let doc = backend.open_or_create_daily(target_date).await?;
            render_note_aid_doc(ctx, &doc, read, path_only)
        }
    }
}

pub async fn run_periodic(ctx: &CliContext, args: PeriodicArgs) -> CliResult {
    let granularity: PeriodicGranularity = args.periodicity.into();
    let target_date = parse_optional_date(args.date.as_deref(), args.now.as_deref())?;
    let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
    let doc = backend
        .open_or_create_periodic(granularity, target_date)
        .await?;
    render_note_aid_doc(ctx, &doc, args.read, args.path_only)
}

pub async fn run_unique(ctx: &CliContext, cmd: UniqueCommand) -> CliResult {
    match cmd {
        UniqueCommand::Create {
            title,
            link_only,
            now,
            read,
        } => {
            let parsed_now = parse_optional_rfc3339(now.as_deref())?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let resp = backend
                .create_unique_note(UniqueNoteRequest {
                    mode: if link_only {
                        UniqueNoteMode::Wikilink
                    } else {
                        UniqueNoteMode::Create
                    },
                    title,
                    now: parsed_now,
                })
                .await?;
            if read || ctx.format() == OutputFormat::Raw {
                if let Some(ref note) = resp.note {
                    return print_raw_bytes(note.content.as_bytes());
                }
                return print_raw_bytes(resp.wikilink.as_bytes());
            }
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&resp),
                OutputFormat::Text => {
                    if link_only {
                        println!("{}", resp.wikilink);
                    } else {
                        println!("{}  {}", resp.path, resp.wikilink);
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}

pub async fn run_random(ctx: &CliContext, args: RandomArgs) -> CliResult {
    let exclude = match args.exclude {
        Some(ref p) => Some(parse_vault_path(p)?),
        None => None,
    };
    let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
    let picked = backend.pick_random_note(exclude.as_ref()).await?;
    let Some(path) = picked else {
        return Err(CliError::not_found("No eligible notes found in vault."));
    };
    if args.read || ctx.format() == OutputFormat::Raw {
        let doc = backend.read_note(&path).await?;
        return print_raw_bytes(doc.content.as_bytes());
    }
    match ctx.format() {
        OutputFormat::Json | OutputFormat::Ndjson => print_json(&json!({ "path": path })),
        OutputFormat::Text => {
            println!("{path}");
            Ok(())
        }
        OutputFormat::Raw => unreachable!(),
    }
}

pub async fn run_template(ctx: &CliContext, cmd: TemplateCommand) -> CliResult {
    match cmd {
        TemplateCommand::List => {
            reject_raw(ctx.format(), "template list")?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let templates = backend.list_templates().await?;
            match ctx.format() {
                OutputFormat::Json => print_json(&json!({ "items": templates })),
                OutputFormat::Ndjson => print_ndjson_items(&templates),
                OutputFormat::Text => {
                    if templates.is_empty() {
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = templates
                        .iter()
                        .map(|t| vec![t.name.clone(), t.path.to_string()])
                        .collect();
                    print_table(&["NAME", "PATH"], &rows)
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        TemplateCommand::Render {
            template_path,
            title,
            date,
            now,
            raw_template,
        } => {
            let rendered = if let Some(ref raw_src) = raw_template {
                let snippet = if raw_src == "-" {
                    read_exact_utf8_note_bytes(read_raw_bytes_from_source("-")?)?
                } else {
                    raw_src.clone()
                };
                let when = parse_optional_rfc3339(now.as_deref())?.unwrap_or_else(Utc::now);
                let target_date = parse_optional_date(date.as_deref(), now.as_deref())?;
                expand_raw_snippet(&snippet, &title, target_date, when)
            } else {
                let path = template_path.ok_or_else(|| {
                    CliError::usage("Provide <template-path> or '--raw-template <snippet|->'.")
                })?;
                let vp = parse_vault_path(&path)?;
                let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
                backend.expand_template(&vp, &title).await?
            };

            match ctx.format() {
                OutputFormat::Raw => print_raw_bytes(rendered.as_bytes()),
                OutputFormat::Json | OutputFormat::Ndjson => {
                    print_json(&json!({ "rendered": rendered }))
                }
                OutputFormat::Text => print_raw_bytes(rendered.as_bytes()),
            }
        }
    }
}

pub async fn run_home(ctx: &CliContext, cmd: HomeCommand) -> CliResult {
    reject_raw(ctx.format(), "home")?;
    match cmd {
        HomeCommand::Get => {
            let conn = ctx.connect()?;
            let home = conn.client.profile().get_home_note().await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&home),
                OutputFormat::Text => {
                    match home.target {
                        Some(t) => {
                            let vid = t.vault_id.map_or_else(|| "-".into(), |v| v.to_string());
                            let p = t.path.map_or_else(|| "-".into(), |p| p.to_string());
                            println!("vault_id: {vid}");
                            println!("path:     {p}");
                        }
                        None => println!("No home note configured."),
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        HomeCommand::Set {
            path,
            vault_id,
            clear,
        } => {
            let conn = ctx.connect()?;
            let target = if clear {
                None
            } else {
                let p = path.ok_or_else(|| {
                    CliError::usage("Provide <path> or pass '--clear' to clear the home note.")
                })?;
                let vp = parse_vault_path(&p)?;
                let vid = match vault_id {
                    Some(id) => VaultId::validated(id).map_err(CliError::usage)?,
                    None => ctx.resolve_vault_id(&conn, None).await?,
                };
                Some(HomeNoteTargetDto {
                    vault_id: Some(vid),
                    path: Some(vp),
                })
            };
            let updated = conn.client.profile().put_home_note(target).await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&updated),
                OutputFormat::Text => {
                    if let Some(t) = updated.target {
                        println!(
                            "Home note set to {} ({}).",
                            t.path.map_or_else(|| "-".into(), |p| p.to_string()),
                            t.vault_id.map_or_else(|| "-".into(), |v| v.to_string())
                        );
                    } else {
                        println!("Cleared home note.");
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}

fn render_note_aid_doc(
    ctx: &CliContext,
    doc: &NoteAidDocumentDto,
    read: bool,
    path_only: bool,
) -> CliResult {
    if read || ctx.format() == OutputFormat::Raw {
        return print_raw_bytes(doc.note.content.as_bytes());
    }
    if path_only {
        println!("{}", doc.note.path);
        return Ok(());
    }
    match ctx.format() {
        OutputFormat::Json | OutputFormat::Ndjson => print_json(doc),
        OutputFormat::Text => {
            println!(
                "{} (created={}, revision={})",
                doc.note.path, doc.created, doc.note.revision
            );
            Ok(())
        }
        OutputFormat::Raw => unreachable!(),
    }
}

fn parse_optional_date(date: Option<&str>, now: Option<&str>) -> CliResult<NaiveDate> {
    if let Some(d) = date {
        return NaiveDate::parse_from_str(d, "%Y-%m-%d").map_err(|e| {
            CliError::usage(format!("Invalid --date '{d}' (expected YYYY-MM-DD): {e}"))
        });
    }
    if let Some(n) = now {
        let dt = DateTime::parse_from_rfc3339(n)
            .map_err(|e| CliError::usage(format!("Invalid RFC 3339 --now '{n}': {e}")))?;
        return Ok(dt.date_naive());
    }
    Ok(Utc::now().date_naive())
}

fn parse_optional_rfc3339(now: Option<&str>) -> CliResult<Option<DateTime<Utc>>> {
    match now {
        Some(n) => Ok(Some(
            DateTime::parse_from_rfc3339(n)
                .map(|d| d.with_timezone(&Utc))
                .map_err(|e| CliError::usage(format!("Invalid RFC 3339 --now '{n}': {e}")))?,
        )),
        None => Ok(None),
    }
}

fn expand_raw_snippet(snippet: &str, title: &str, date: NaiveDate, now: DateTime<Utc>) -> String {
    snippet
        .replace("{{title}}", title)
        .replace("{{date}}", &date.format("%Y-%m-%d").to_string())
        .replace("{{time}}", &now.format("%H:%M").to_string())
}
