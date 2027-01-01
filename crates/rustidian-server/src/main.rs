//! `rustidian-server` CLI binary.

use clap::{Args, Parser, Subcommand, ValueEnum};
use rustidian_protocol::AuthMode;
use rustidian_server::ServerConfig;
use std::{net::SocketAddr, path::PathBuf};

#[derive(Parser, Debug)]
#[command(
    name = "rustidian-server",
    version,
    about = "Rustidian HTTP/SSE/WebSocket collaborative server and MCP host"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    #[command(flatten)]
    serve: ServeArgs,

    /// Run as a local newline-delimited JSON-RPC MCP stdio server (Stage 4b hook).
    #[arg(long, default_value_t = false)]
    stdio: bool,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Start the HTTP/SSE/WebSocket server (default).
    Serve(ServeArgs),
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum CliAuthMode {
    None,
    #[value(name = "oauth2-embedded")]
    OAuth2Embedded,
    #[value(name = "oauth2-external")]
    OAuth2External,
}

impl From<CliAuthMode> for AuthMode {
    fn from(value: CliAuthMode) -> Self {
        match value {
            CliAuthMode::None => Self::None,
            CliAuthMode::OAuth2Embedded => Self::OAuth2Embedded,
            CliAuthMode::OAuth2External => Self::OAuth2External,
        }
    }
}

#[derive(Args, Debug, Clone)]
struct ServeArgs {
    /// TCP socket address to bind (defaults to loopback 127.0.0.1:4193).
    #[arg(long, env = "RUSTIDIAN_LISTEN", default_value = "127.0.0.1:4193")]
    listen: SocketAddr,

    /// Optional Unix domain socket path (`0600` permissions on Unix).
    #[arg(long, env = "RUSTIDIAN_UNIX_SOCKET")]
    unix_socket: Option<PathBuf>,

    /// Persistent server state directory (redb catalog, recovery, collab sidecars, trash).
    #[arg(long, env = "RUSTIDIAN_STATE_DIR")]
    state_dir: Option<PathBuf>,

    /// Root directory under which dynamically created vaults are stored.
    #[arg(long, env = "RUSTIDIAN_VAULTS_ROOT")]
    vaults_root: Option<PathBuf>,

    /// Register an initial vault as `<id>=<path>` (or `<path>` deriving id from folder name). Repeatable.
    #[arg(long = "vault", value_name = "ID=DIR")]
    vaults: Vec<String>,

    /// Authentication mode (`none`, `oauth2-embedded`, `oauth2-external`).
    #[arg(long, env = "RUSTIDIAN_AUTH_MODE", value_enum, default_value = "none")]
    auth_mode: CliAuthMode,

    /// Public base URL advertised in OAuth metadata and resource indicators.
    #[arg(long, env = "RUSTIDIAN_PUBLIC_BASE_URL")]
    public_base_url: Option<String>,

    /// Explicitly permit `auth-mode=none` on a non-loopback interface (trusted mesh only).
    #[arg(long, default_value_t = false)]
    allow_unauthenticated_remote: bool,

    /// External IdP issuer URL (`oauth2-external` mode).
    #[arg(long, env = "RUSTIDIAN_EXTERNAL_IDP_ISSUER")]
    external_idp_issuer: Option<String>,

    /// External IdP JWKS URI (`oauth2-external` mode).
    #[arg(long, env = "RUSTIDIAN_EXTERNAL_IDP_JWKS_URI")]
    external_idp_jwks_uri: Option<String>,

    /// Bootstrap initial owner account as `<username>:<password>` (idempotent).
    #[arg(long, env = "RUSTIDIAN_BOOTSTRAP_OWNER", value_name = "USER:PASS")]
    bootstrap_owner: Option<String>,

    /// Write a freshly generated bootstrap owner PAT to this file (`0600`) on first startup.
    #[arg(long, env = "RUSTIDIAN_BOOTSTRAP_OWNER_PAT_FILE")]
    bootstrap_owner_pat_file: Option<PathBuf>,

    /// Optional directory containing the built WASM web UI (`dist/`) to serve at `/`.
    /// Defaults to `./dist` if `./dist/index.html` exists.
    #[arg(long, env = "RUSTIDIAN_WEB_DIR")]
    web_dir: Option<PathBuf>,
}

fn parse_vault_spec(spec: &str) -> Result<(String, PathBuf), String> {
    if let Some((id, path)) = spec.split_once('=') {
        let trimmed_id = id.trim();
        let trimmed_path = path.trim();
        if trimmed_id.is_empty() || trimmed_path.is_empty() {
            return Err(format!("invalid --vault '{spec}': expected <id>=<dir>"));
        }
        Ok((trimmed_id.to_owned(), PathBuf::from(trimmed_path)))
    } else {
        let p = PathBuf::from(spec.trim());
        let id = p
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("cannot derive vault id from path '{spec}'"))?
            .to_owned();
        Ok((id, p))
    }
}

fn default_state_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("rustidian-server");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("rustidian-server");
    }
    PathBuf::from(".rustidian-server-state")
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    let args = match cli.command {
        Some(Command::Serve(s)) => s,
        None => cli.serve,
    };

    let mut initial_vaults = Vec::with_capacity(args.vaults.len());
    for spec in &args.vaults {
        match parse_vault_spec(spec) {
            Ok(pair) => initial_vaults.push(pair),
            Err(err) => {
                eprintln!("error: {err}");
                std::process::exit(2);
            }
        }
    }

    if cli.stdio {
        let state_dir = args.state_dir.unwrap_or_else(|| {
            std::env::temp_dir().join(format!("rustidian-mcp-stdio-{}", std::process::id()))
        });
        let mut config = ServerConfig::loopback(state_dir);
        config.vaults_root = args.vaults_root;
        config.initial_vaults = initial_vaults;
        config.auth_mode = AuthMode::None;
        if let Err(err) = rustidian_server::mcp::stdio::run(config).await {
            eprintln!("rustidian-server --stdio error: {err}");
            std::process::exit(1);
        }
        return;
    }

    let bootstrap_owner = match args.bootstrap_owner.as_deref() {
        Some(raw) => match raw.split_once(':') {
            Some((u, p)) if !u.is_empty() && !p.is_empty() => Some((u.to_owned(), p.to_owned())),
            _ => {
                eprintln!("error: --bootstrap-owner must be formatted as <username>:<password>");
                std::process::exit(2);
            }
        },
        None => None,
    };

    let mut config = ServerConfig::loopback(args.state_dir.unwrap_or_else(default_state_dir));
    config.listen_addr = args.listen;
    config.unix_socket = args.unix_socket;
    config.vaults_root = args.vaults_root;
    config.initial_vaults = initial_vaults;
    config.auth_mode = args.auth_mode.into();
    config.public_base_url = args.public_base_url;
    config.allow_unauthenticated_remote = args.allow_unauthenticated_remote;
    config.external_idp_issuer = args.external_idp_issuer;
    config.external_idp_jwks_uri = args.external_idp_jwks_uri;
    config.bootstrap_owner = bootstrap_owner;
    config.bootstrap_owner_pat_file = args.bootstrap_owner_pat_file;
    config.web_dir = args.web_dir.or_else(|| {
        let candidate = PathBuf::from("dist");
        candidate.join("index.html").is_file().then_some(candidate)
    });

    if let Err(err) = rustidian_server::serve(config).await {
        eprintln!("rustidian-server error: {err}");
        std::process::exit(1);
    }
}
