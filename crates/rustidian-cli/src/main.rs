//! `rustidian-cli`: backend-blind Rustidian CLI and MCP `stdio` bridge.

mod cli;
mod commands;
mod config;
mod context;
mod error;
mod output;

use crate::{cli::Cli, context::CliContext, error::exit_code};
use clap::Parser;
use std::process::ExitCode;

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(parsed) => parsed,
        Err(err) => {
            let code = match err.kind() {
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => {
                    let _ = err.print();
                    exit_code::OK
                }
                _ => {
                    let _ = err.print();
                    exit_code::USAGE_OR_VALIDATION
                }
            };
            return ExitCode::from(code as u8);
        }
    };

    let json_hint = cli.global.json
        || cli.global.format == Some(output::OutputFormat::Json)
        || std::env::var("RUSTIDIAN_FORMAT")
            .ok()
            .is_some_and(|v| v.eq_ignore_ascii_case("json"));

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("Error (500 internal_error): failed to initialize runtime: {err}");
            return ExitCode::from(exit_code::INTERNAL_ERROR as u8);
        }
    };

    let exit = runtime.block_on(async move {
        let ctx = match CliContext::new(cli.global) {
            Ok(ctx) => ctx,
            Err(err) => {
                err.render_stderr(json_hint);
                return err.exit_code;
            }
        };
        let json_mode = ctx.json_mode();
        match commands::dispatch(&ctx, cli.command).await {
            Ok(()) => exit_code::OK,
            Err(err) => {
                err.render_stderr(json_mode);
                err.exit_code
            }
        }
    });

    ExitCode::from(exit as u8)
}
