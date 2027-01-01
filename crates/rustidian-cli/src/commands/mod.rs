//! Top-level command dispatcher routing every CLI subcommand to its domain module.

pub mod account;
pub mod admin;
pub mod assets;
pub mod collab;
pub mod entries;
pub mod mcp;
pub mod note;
pub mod note_aids;
pub mod profile;
pub mod recovery;
pub mod search;
pub mod server;
pub mod vault;
pub mod vault_state;

use crate::{
    cli::{Cli, Command},
    context::CliContext,
    error::CliResult,
};
use clap::CommandFactory;
use clap_complete::generate;
use std::io;

pub async fn dispatch(ctx: &CliContext, command: Command) -> CliResult {
    match command {
        Command::Server { command } => server::run(ctx, command).await,
        Command::Vault { command } => vault::run(ctx, command).await,
        Command::Note { command } => note::run(ctx, command).await,
        Command::Folder { command } => entries::run_folder(ctx, command).await,
        Command::Entry { command } => entries::run_entry(ctx, command).await,
        Command::Trash { command } => entries::run_trash(ctx, command).await,
        Command::Attachment { command } => assets::run_attachment(ctx, command).await,
        Command::Drawing { command } => assets::run_drawing(ctx, command).await,
        Command::Search { command } => search::run_search(ctx, command).await,
        Command::Graph { command } => search::run_graph(ctx, command).await,
        Command::Daily { command } => note_aids::run_daily(ctx, command).await,
        Command::Periodic(args) => note_aids::run_periodic(ctx, args).await,
        Command::Unique { command } => note_aids::run_unique(ctx, command).await,
        Command::Random(args) => note_aids::run_random(ctx, args).await,
        Command::Template { command } => note_aids::run_template(ctx, command).await,
        Command::Home { command } => note_aids::run_home(ctx, command).await,
        Command::Recovery { command } => recovery::run(ctx, command).await,
        Command::Bookmark { command } => vault_state::run_bookmark(ctx, command).await,
        Command::ExplorerOrder { command } => vault_state::run_explorer_order(ctx, command).await,
        Command::Workspace { command } => vault_state::run_workspace(ctx, command).await,
        Command::TableLayouts { command } => vault_state::run_table_layouts(ctx, command).await,
        Command::VaultSettings { command } => vault_state::run_vault_settings(ctx, command).await,
        Command::Prefs { command } => profile::run_prefs(ctx, command).await,
        Command::Uri { command } => profile::run_uri(ctx, command).await,
        Command::Collab { command } => collab::run_collab(ctx, command).await,
        Command::Lock { command } => collab::run_lock(ctx, command).await,
        Command::Account { command } => account::run(ctx, command).await,
        Command::Admin { command } => admin::run(ctx, command).await,
        Command::Mcp { command } => mcp::run(ctx, command).await,
        Command::Completions { shell } => {
            let mut cmd = Cli::command();
            generate(shell, &mut cmd, "rustidian-cli", &mut io::stdout());
            Ok(())
        }
    }
}
