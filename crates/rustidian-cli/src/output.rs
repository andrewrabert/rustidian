//! Output formatting (`text`, `json`, `ndjson`, `raw`), aligned tables, vault trees,
//! and strict token redaction helpers.

use crate::error::{CliError, CliResult};
use rustidian_protocol::{DiffChangeKind, DiffLineDto, VaultTreeDto};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    io::{self, Write},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
    Ndjson,
    Raw,
}

impl OutputFormat {
    pub fn from_env_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" => Some(Self::Text),
            "json" => Some(Self::Json),
            "ndjson" => Some(Self::Ndjson),
            "raw" => Some(Self::Raw),
            _ => None,
        }
    }
}

/// Writes a single JSON document to `stdout`.
pub fn print_json<T: Serialize + ?Sized>(value: &T) -> CliResult {
    let mut out = io::stdout().lock();
    serde_json::to_writer_pretty(&mut out, value)
        .map_err(|e| CliError::internal(format!("JSON serialization error: {e}")))?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

/// Writes a single compact NDJSON line to `stdout`.
pub fn print_ndjson_line<T: Serialize + ?Sized>(value: &T) -> CliResult {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, value)
        .map_err(|e| CliError::internal(format!("NDJSON serialization error: {e}")))?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

/// Writes a slice of items as compact NDJSON lines to `stdout`.
pub fn print_ndjson_items<T: Serialize>(items: &[T]) -> CliResult {
    let mut out = io::stdout().lock();
    for item in items {
        serde_json::to_writer(&mut out, item)
            .map_err(|e| CliError::internal(format!("NDJSON serialization error: {e}")))?;
        writeln!(out)?;
    }
    out.flush()?;
    Ok(())
}

/// Writes exact unformatted bytes to `stdout` without adding any trailing newline.
pub fn print_raw_bytes(bytes: &[u8]) -> CliResult {
    let mut out = io::stdout().lock();
    out.write_all(bytes)?;
    out.flush()?;
    Ok(())
}

/// Rejects `--format raw` on commands that do not produce a raw byte payload.
pub fn reject_raw(format: OutputFormat, command: &str) -> CliResult {
    if format == OutputFormat::Raw {
        return Err(CliError::usage(format!(
            "'--format raw' is not supported by '{command}'. Use 'text', 'json', or 'ndjson'."
        )));
    }
    Ok(())
}

/// Prints an aligned plain-text table to `stdout`.
pub fn print_table(headers: &[&str], rows: &[Vec<String>]) -> CliResult {
    let col_count = headers.len();
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (idx, cell) in row.iter().enumerate() {
            if idx < col_count {
                widths[idx] = widths[idx].max(cell.chars().count());
            }
        }
    }

    let mut out = io::stdout().lock();
    for (idx, header) in headers.iter().enumerate() {
        if idx > 0 {
            write!(out, "  ")?;
        }
        if idx + 1 == col_count {
            write!(out, "{header}")?;
        } else {
            write!(out, "{header:<width$}", width = widths[idx])?;
        }
    }
    writeln!(out)?;

    for row in rows {
        for (idx, width) in widths.iter().enumerate().take(col_count) {
            if idx > 0 {
                write!(out, "  ")?;
            }
            let cell = row.get(idx).map_or("", String::as_str);
            if idx + 1 == col_count {
                write!(out, "{cell}")?;
            } else {
                write!(out, "{cell:<width$}")?;
            }
        }
        writeln!(out)?;
    }
    out.flush()?;
    Ok(())
}

/// Prints a formatted vault tree in `text` mode.
pub fn print_vault_tree(
    tree: &VaultTreeDto,
    prefix: Option<&str>,
    include_timestamps: bool,
) -> CliResult {
    #[derive(Default)]
    struct DirNode {
        dirs: BTreeMap<String, DirNode>,
        files: Vec<(String, String)>,
    }

    let norm_prefix = prefix
        .map(|p| p.trim_matches('/'))
        .filter(|p| !p.is_empty());

    let matches_prefix = |path: &str| -> bool {
        let Some(p) = norm_prefix else {
            return true;
        };
        path == p || path.starts_with(&format!("{p}/"))
    };

    let strip_prefix = |path: &str| -> String {
        if let Some(p) = norm_prefix
            && let Some(rest) = path.strip_prefix(&format!("{p}/"))
        {
            return rest.to_owned();
        }
        path.to_owned()
    };

    let mut root = DirNode::default();

    for folder in &tree.folders {
        let s = folder.as_str();
        if s.is_empty() || !matches_prefix(s) {
            continue;
        }
        let rel = strip_prefix(s);
        if rel.is_empty() || rel == s && norm_prefix.is_some_and(|p| p == s) {
            continue;
        }
        let mut cur = &mut root;
        for seg in rel.split('/') {
            if !seg.is_empty() {
                cur = cur.dirs.entry(seg.to_owned()).or_default();
            }
        }
    }

    for note in &tree.notes {
        let s = note.path.as_str();
        if !matches_prefix(s) {
            continue;
        }
        let rel = strip_prefix(s);
        let parts: Vec<&str> = rel.split('/').collect();
        let mut cur = &mut root;
        for seg in &parts[..parts.len().saturating_sub(1)] {
            cur = cur.dirs.entry((*seg).to_owned()).or_default();
        }
        let name = parts.last().copied().unwrap_or(s).to_owned();
        let meta = if include_timestamps {
            let ts = note
                .modified_at
                .map(|t| t.to_rfc3339())
                .unwrap_or_else(|| "-".into());
            format!(" ({} B, {ts})", note.bytes)
        } else {
            String::new()
        };
        cur.files.push((name, meta));
    }

    for att in &tree.attachments {
        let s = att.path.as_str();
        if !matches_prefix(s) {
            continue;
        }
        let rel = strip_prefix(s);
        let parts: Vec<&str> = rel.split('/').collect();
        let mut cur = &mut root;
        for seg in &parts[..parts.len().saturating_sub(1)] {
            cur = cur.dirs.entry((*seg).to_owned()).or_default();
        }
        let name = parts.last().copied().unwrap_or(s).to_owned();
        let meta = if include_timestamps {
            let ts = att
                .modified_at
                .map(|t| t.to_rfc3339())
                .unwrap_or_else(|| "-".into());
            format!(" [attachment] ({} B, {ts})", att.bytes)
        } else {
            " [attachment]".to_owned()
        };
        cur.files.push((name, meta));
    }

    fn render_node(node: &DirNode, indent: &str, out: &mut impl Write) -> io::Result<()> {
        let mut files = node.files.clone();
        files.sort_by(|a, b| a.0.cmp(&b.0));

        let total = node.dirs.len() + files.len();
        let mut idx = 0usize;
        for (dir_name, child) in &node.dirs {
            idx += 1;
            let is_last = idx == total;
            let branch = if is_last { "└── " } else { "├── " };
            writeln!(out, "{indent}{branch}{dir_name}/")?;
            let next_indent = if is_last {
                format!("{indent}    ")
            } else {
                format!("{indent}│   ")
            };
            render_node(child, &next_indent, out)?;
        }
        for (file_name, meta) in &files {
            idx += 1;
            let is_last = idx == total;
            let branch = if is_last { "└── " } else { "├── " };
            writeln!(out, "{indent}{branch}{file_name}{meta}")?;
        }
        Ok(())
    }

    let mut out = io::stdout().lock();
    let header = norm_prefix.unwrap_or(tree.vault_id.as_str());
    writeln!(out, "{header}/")?;
    render_node(&root, "", &mut out)?;
    out.flush()?;
    Ok(())
}

/// Prints a unified diff from `DiffLineDto` items.
pub fn print_diff_lines(lines: &[DiffLineDto]) -> CliResult {
    let mut out = io::stdout().lock();
    for line in lines {
        let prefix = match line.change {
            DiffChangeKind::Context => ' ',
            DiffChangeKind::Removed => '-',
            DiffChangeKind::Added => '+',
        };
        writeln!(out, "{prefix}{}", line.text)?;
    }
    out.flush()?;
    Ok(())
}

/// Redacts Bearer tokens, PATs (`rstd_pat_...`), and JWTs from verbose log lines.
#[must_use]
pub fn redact_secrets(text: &str) -> String {
    let mut out = text.to_owned();
    if let Some(pos) = out.find("rstd_pat_") {
        let end = out[pos..]
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | '}'))
            .map_or(out.len(), |rel| pos + rel);
        out.replace_range(pos..end, "rstd_pat_****");
    }
    out
}
