//! `search` and `graph` commands.

use crate::{
    cli::{GraphCommand, GraphFilterArgs, SearchCommand, SearchKindArg},
    context::{
        CliContext, parse_vault_path, read_exact_utf8_note_bytes, read_raw_bytes_from_source,
    },
    error::{CliError, CliResult},
    output::{OutputFormat, print_json, print_ndjson_items, print_table, reject_raw},
};
use chrono::{NaiveDate, Utc};
use rustidian_protocol::{
    DataviewStatus, EntryKind, GraphFocusDto, GraphGroupDto, GraphOptionsDto, LocalGraphRequestDto,
};
use serde_json::json;

pub async fn run_search(ctx: &CliContext, cmd: SearchCommand) -> CliResult {
    reject_raw(ctx.format(), "search")?;
    match cmd {
        SearchCommand::Files { query, kind, limit } => {
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let mut matches = backend.search_files(&query, limit).await?;
            match kind {
                SearchKindArg::All | SearchKindArg::Links => {}
                SearchKindArg::Notes => matches.retain(|m| m.kind == EntryKind::Note),
                SearchKindArg::Folders => matches.retain(|m| m.kind == EntryKind::Folder),
            }
            match ctx.format() {
                OutputFormat::Json => print_json(&json!({
                    "query": query,
                    "matches": matches,
                })),
                OutputFormat::Ndjson => print_ndjson_items(&matches),
                OutputFormat::Text => {
                    if matches.is_empty() {
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = matches
                        .iter()
                        .map(|m| {
                            vec![
                                m.path.to_string(),
                                format!("{:?}", m.kind),
                                format!("{:.1}", m.score),
                                m.title.clone().unwrap_or_default(),
                            ]
                        })
                        .collect();
                    print_table(&["PATH", "KIND", "SCORE", "TITLE"], &rows)
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        SearchCommand::Query {
            expr,
            limit,
            cursor,
            no_previews,
        } => {
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let mut result = backend.run_query(&expr, limit, cursor.as_deref()).await?;
            if no_previews {
                for m in &mut result.matches {
                    m.preview = None;
                }
            }
            match ctx.format() {
                OutputFormat::Json => print_json(&result),
                OutputFormat::Ndjson => print_ndjson_items(&result.matches),
                OutputFormat::Text => {
                    if result.matches.is_empty() {
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = result
                        .matches
                        .iter()
                        .map(|m| {
                            let preview = match &m.preview {
                                Some(p) => {
                                    let ln = p.line.map(|l| format!("L{l}: ")).unwrap_or_default();
                                    format!("{ln}{}{}{}", p.before, p.matched, p.after)
                                }
                                None => String::new(),
                            };
                            vec![m.path.to_string(), m.title.clone(), preview]
                        })
                        .collect();
                    if no_previews {
                        let short: Vec<Vec<String>> = rows
                            .into_iter()
                            .map(|r| vec![r[0].clone(), r[1].clone()])
                            .collect();
                        print_table(&["PATH", "TITLE"], &short)
                    } else {
                        print_table(&["PATH", "TITLE", "PREVIEW"], &rows)
                    }
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        SearchCommand::Dataview {
            expr,
            file,
            source_path: _,
            today,
        } => {
            let query_src = match (expr, file) {
                (Some(q), None) => q,
                (None, Some(ref f)) => {
                    let bytes = read_raw_bytes_from_source(f)?;
                    read_exact_utf8_note_bytes(bytes)?
                }
                (Some(_), Some(_)) => {
                    return Err(CliError::usage(
                        "Specify either a positional Dataview query or '--file', not both.",
                    ));
                }
                (None, None) => {
                    return Err(CliError::usage(
                        "Provide a Dataview query expression or '--file <path|->'.",
                    ));
                }
            };
            let date = match today {
                Some(ref raw) => NaiveDate::parse_from_str(raw, "%Y-%m-%d").map_err(|e| {
                    CliError::usage(format!(
                        "Invalid --today date '{raw}' (expected YYYY-MM-DD): {e}"
                    ))
                })?,
                None => Utc::now().date_naive(),
            };
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let outcome = backend.evaluate_dataview(&query_src, date).await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&outcome),
                OutputFormat::Text => {
                    if outcome.status == DataviewStatus::Unsupported {
                        let reason = outcome
                            .reason
                            .as_deref()
                            .unwrap_or("Unsupported Dataview query.");
                        return Err(CliError::usage(reason));
                    }
                    if let Some(table) = outcome.table {
                        let header_refs: Vec<&str> =
                            table.headers.iter().map(String::as_str).collect();
                        let rows: Vec<Vec<String>> = table
                            .rows
                            .iter()
                            .map(|row| row.iter().map(|c| c.text.clone()).collect())
                            .collect();
                        print_table(&header_refs, &rows)?;
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
        SearchCommand::ResolveLink {
            first,
            second,
            from,
        } => {
            let (source_opt, target) = match (from, second) {
                (Some(f), None) => (Some(parse_vault_path(&f)?), first),
                (None, Some(t)) => (Some(parse_vault_path(&first)?), t),
                (None, None) => (None, first),
                (Some(f), Some(t)) => (Some(parse_vault_path(&f)?), t),
            };
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let res = backend.resolve_link(source_opt.as_ref(), &target).await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&res),
                OutputFormat::Text => {
                    if res.resolved {
                        let p = res
                            .path
                            .as_ref()
                            .map(ToString::to_string)
                            .unwrap_or_default();
                        let frag = res
                            .fragment
                            .as_deref()
                            .map(|f| format!("#{f}"))
                            .unwrap_or_default();
                        println!("{p}{frag} ({:?})", res.kind);
                    } else {
                        println!("<unresolved>");
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}

pub async fn run_graph(ctx: &CliContext, cmd: GraphCommand) -> CliResult {
    reject_raw(ctx.format(), "graph")?;
    match cmd {
        GraphCommand::Global(filters) => {
            let opts = build_graph_options(&filters)?;
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let graph = backend.graph_global(&opts).await?;
            render_graph(ctx, &graph)
        }
        GraphCommand::Local {
            path,
            depth,
            incoming,
            no_incoming,
            outgoing,
            no_outgoing,
            neighbor_links,
            filters,
        } => {
            if !(1..=5).contains(&depth) {
                return Err(CliError::usage("--depth must be between 1 and 5."));
            }
            let root = parse_vault_path(&path)?;
            let options = build_graph_options(&filters)?;
            let req = LocalGraphRequestDto {
                options,
                root,
                depth,
                incoming: !no_incoming || incoming,
                outgoing: !no_outgoing || outgoing,
                neighbor_links,
            };
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let graph = backend.graph_local(&req).await?;
            render_graph(ctx, &graph)
        }
        GraphCommand::Facets => {
            let (_conn, _vid, backend) = ctx.open_active_vault(None).await?;
            let facets = backend.graph_facets().await?;
            match ctx.format() {
                OutputFormat::Json | OutputFormat::Ndjson => print_json(&facets),
                OutputFormat::Text => {
                    println!("authors ({}):", facets.authors.len());
                    for (k, label) in &facets.authors {
                        println!("  {k} ({label})");
                    }
                    println!("types ({}):", facets.types.len());
                    for (k, label) in &facets.types {
                        println!("  {k} ({label})");
                    }
                    println!("folders ({}):", facets.folders.len());
                    for f in &facets.folders {
                        println!("  {f}");
                    }
                    Ok(())
                }
                OutputFormat::Raw => unreachable!(),
            }
        }
    }
}

fn render_graph(ctx: &CliContext, graph: &rustidian_protocol::GraphDto) -> CliResult {
    match ctx.format() {
        OutputFormat::Json | OutputFormat::Ndjson => print_json(graph),
        OutputFormat::Text => {
            println!(
                "nodes={} edges={} orphans={} revision={}",
                graph.nodes.len(),
                graph.edges.len(),
                graph.orphans.len(),
                graph.vault_revision
            );
            for n in &graph.nodes {
                println!("  [{}] {} ({:?})", n.index, n.path, n.kind);
            }
            Ok(())
        }
        OutputFormat::Raw => unreachable!(),
    }
}

fn build_graph_options(args: &GraphFilterArgs) -> CliResult<GraphOptionsDto> {
    let mut groups = Vec::with_capacity(args.groups.len());
    for raw in &args.groups {
        let (query, hex) = raw.rsplit_once('=').ok_or_else(|| {
            CliError::usage(format!(
                "Invalid --group '{raw}'. Expected QUERY=RRGGBBAA (e.g. 'tag:#blocked=e05252ff')."
            ))
        })?;
        let color = parse_hex_rgba(hex)?;
        groups.push(GraphGroupDto {
            query: query.to_owned(),
            color,
        });
    }
    let orphans = !args.no_orphans || args.orphans;
    Ok(GraphOptionsDto {
        filter: args.filter.clone(),
        focus: GraphFocusDto {
            author: args.authors.clone(),
            note_type: args.note_types.clone(),
            folder: args.folders.clone(),
            show_authors: args.show_authors,
        },
        groups,
        tags: args.tags,
        attachments: args.attachments,
        existing_only: args.existing_only,
        orphans,
    })
}

fn parse_hex_rgba(hex: &str) -> CliResult<[u8; 4]> {
    let s = hex.trim().trim_start_matches('#');
    if s.len() != 8 && s.len() != 6 {
        return Err(CliError::usage(format!(
            "Invalid color '{hex}'. Expected 6-digit RRGGBB or 8-digit RRGGBBAA hex."
        )));
    }
    let r = u8::from_str_radix(&s[0..2], 16)
        .map_err(|_| CliError::usage(format!("Invalid hex color '{hex}'.")))?;
    let g = u8::from_str_radix(&s[2..4], 16)
        .map_err(|_| CliError::usage(format!("Invalid hex color '{hex}'.")))?;
    let b = u8::from_str_radix(&s[4..6], 16)
        .map_err(|_| CliError::usage(format!("Invalid hex color '{hex}'.")))?;
    let a = if s.len() == 8 {
        u8::from_str_radix(&s[6..8], 16)
            .map_err(|_| CliError::usage(format!("Invalid hex color '{hex}'.")))?
    } else {
        0xff
    };
    Ok([r, g, b, a])
}
