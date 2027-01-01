//! Backend-blind execution context (`Box<dyn ServerClient>`), credential store wiring,
//! vault selection (§2.3), byte-exact stdin/file readers, and confirmation prompts.

use crate::{
    cli::GlobalArgs,
    config::{ResolvedBackendTarget, ResolvedConfig},
    error::{CliError, CliResult},
    output::OutputFormat,
};
use rustidian_client::{
    CredentialStore, EncryptedFileCredentialStore, LocalClient, MemoryCredentialStore,
    RemoteClient, RemoteClientConfig, SecretString, ServerClient, StoredCredential, VaultBackend,
    remote::http::HttpTransport,
};
use rustidian_protocol::{OAuthScope, VaultId, VaultPath};
use std::{
    fs,
    io::{self, BufRead, IsTerminal, Read, Write},
    path::Path,
    str::FromStr,
    sync::Arc,
};

/// Wraps a persistent credential store while allowing an ephemeral per-invocation
/// bearer token override (`--token`, `--token-env`, or `RUSTIDIAN_TOKEN`) that is
/// never written to disk.
struct OverrideCredentialStore {
    override_token: Option<SecretString>,
    inner: Arc<dyn CredentialStore>,
}

impl CredentialStore for OverrideCredentialStore {
    fn get(
        &self,
        server_id: &rustidian_protocol::ServerId,
    ) -> Result<Option<StoredCredential>, rustidian_client::ClientError> {
        if let Some(ref tok) = self.override_token {
            return Ok(Some(StoredCredential::PersonalAccessToken {
                token: tok.clone(),
            }));
        }
        self.inner.get(server_id)
    }

    fn set(
        &self,
        server_id: &rustidian_protocol::ServerId,
        credential: StoredCredential,
    ) -> Result<(), rustidian_client::ClientError> {
        self.inner.set(server_id, credential)
    }

    fn delete(
        &self,
        server_id: &rustidian_protocol::ServerId,
    ) -> Result<(), rustidian_client::ClientError> {
        self.inner.delete(server_id)
    }

    fn backend_label(&self) -> &'static str {
        if self.override_token.is_some() {
            "Environment / CLI token override"
        } else {
            self.inner.backend_label()
        }
    }
}

/// Constructed backend-blind client plus resolved metadata.
pub struct ConnectedClient {
    pub client: Box<dyn ServerClient>,
    pub local_default_vault: Option<VaultId>,
    pub remote_http: Option<HttpTransport>,
}

/// Shared execution context passed to every command handler.
pub struct CliContext {
    pub global: GlobalArgs,
    pub config: ResolvedConfig,
    pub persistent_creds: Arc<EncryptedFileCredentialStore>,
}

impl CliContext {
    pub fn new(global: GlobalArgs) -> CliResult<Self> {
        let config = ResolvedConfig::resolve(&global)?;
        let persistent_creds = Arc::new(EncryptedFileCredentialStore::new(&config.xdg.state_dir));
        Ok(Self {
            global,
            config,
            persistent_creds,
        })
    }

    #[must_use]
    pub fn format(&self) -> OutputFormat {
        self.config.format
    }

    #[must_use]
    pub fn json_mode(&self) -> bool {
        self.config.format == OutputFormat::Json
    }

    pub fn verbose_log(&self, level: u8, msg: &str) {
        if self.config.verbose >= level && !self.config.quiet {
            eprintln!("[rustidian-cli] {}", crate::output::redact_secrets(msg));
        }
    }

    /// Builds a credential store respecting ephemeral `--token` / `RUSTIDIAN_TOKEN` overrides.
    #[must_use]
    pub fn credential_store(&self) -> Arc<dyn CredentialStore> {
        if let Some(ref tok) = self.config.token_override {
            Arc::new(OverrideCredentialStore {
                override_token: Some(SecretString::new(tok.clone())),
                inner: Arc::clone(&self.persistent_creds) as Arc<dyn CredentialStore>,
            })
        } else {
            Arc::clone(&self.persistent_creds) as Arc<dyn CredentialStore>
        }
    }

    /// Constructs the backend-blind `Box<dyn ServerClient>` for the resolved target.
    pub fn connect(&self) -> CliResult<ConnectedClient> {
        match &self.config.target {
            ResolvedBackendTarget::Local { dir, .. } => {
                self.verbose_log(1, &format!("connecting LocalClient to '{}'", dir.display()));
                let (local, vault_id) = LocalClient::for_vault_dir(dir, &self.config.xdg.state_dir)?;
                Ok(ConnectedClient {
                    client: Box::new(local),
                    local_default_vault: Some(vault_id),
                    remote_http: None,
                })
            }
            ResolvedBackendTarget::Remote {
                url,
                server_id,
                allow_insecure_http,
                ..
            } => {
                self.verbose_log(1, &format!("connecting RemoteClient to '{url}'"));
                let mut cfg =
                    RemoteClientConfig::new(server_id.clone(), url, self.credential_store());
                cfg.allow_insecure_http = *allow_insecure_http;
                cfg.wal_base_dir = Some(self.config.xdg.state_dir.join("collab-wal"));
                let remote = RemoteClient::new(cfg)?;
                let http = remote.transport().clone();
                Ok(ConnectedClient {
                    client: Box::new(remote),
                    local_default_vault: None,
                    remote_http: Some(http),
                })
            }
            ResolvedBackendTarget::Unresolved => Err(CliError::usage(
                "No target server or local vault resolved.",
            )
            .with_hint(
                "Pass '--local <dir>', '--server <url>', set RUSTIDIAN_SERVER/RUSTIDIAN_DEFAULT_VAULT, \
                 or run 'rustidian-cli server add <name> <url> --use'.",
            )),
        }
    }

    /// Builds a `RemoteClient` specifically for an unauthenticated or custom-credential operation.
    pub fn connect_remote_with_token(&self, token: Option<&str>) -> CliResult<RemoteClient> {
        let ResolvedBackendTarget::Remote {
            url,
            server_id,
            allow_insecure_http,
            ..
        } = &self.config.target
        else {
            return Err(CliError::capability_unsupported(
                "This operation requires a remote or local-daemon server target.",
            ));
        };
        let store: Arc<dyn CredentialStore> = match token {
            Some(tok) => {
                let mem = Arc::new(MemoryCredentialStore::new());
                mem.set(
                    server_id,
                    StoredCredential::PersonalAccessToken {
                        token: SecretString::new(tok),
                    },
                )?;
                mem
            }
            None => self.credential_store(),
        };
        let mut cfg = RemoteClientConfig::new(server_id.clone(), url, store);
        cfg.allow_insecure_http = *allow_insecure_http;
        Ok(RemoteClient::new(cfg)?)
    }

    /// Resolves the active `VaultId` per `docs/specs/CLI_SURFACE.md` §2.3.
    pub async fn resolve_vault_id(
        &self,
        conn: &ConnectedClient,
        explicit: Option<&str>,
    ) -> CliResult<VaultId> {
        let selector = explicit.or(self.config.vault_selector.as_deref());

        if selector.is_none()
            && let Some(ref local_vid) = conn.local_default_vault
        {
            return Ok(local_vid.clone());
        }

        let vaults = conn.client.list_vaults().await?;

        if let Some(sel) = selector {
            // 1. Exact VaultId match
            if let Some(v) = vaults.iter().find(|v| v.id.as_str() == sel) {
                return Ok(v.id.clone());
            }
            // 2. Unique case-insensitive name match
            let matches: Vec<_> = vaults
                .iter()
                .filter(|v| v.name.eq_ignore_ascii_case(sel))
                .collect();
            return match matches.len() {
                0 => Err(CliError::not_found(format!("Vault '{sel}' not found."))),
                1 => Ok(matches[0].id.clone()),
                _ => {
                    let ids: Vec<String> = matches
                        .iter()
                        .map(|v| format!("{} ({})", v.id, v.name))
                        .collect();
                    Err(CliError::usage(format!(
                        "Vault selector '{sel}' is ambiguous; matching vaults: {}. Specify an exact vault_id with '--vault'.",
                        ids.join(", ")
                    )))
                }
            };
        }

        // No selector provided: auto-select iff exactly 1 vault is accessible.
        match vaults.len() {
            0 => Err(CliError::not_found("No accessible vaults found.")),
            1 => Ok(vaults[0].id.clone()),
            _ => {
                let ids: Vec<String> = vaults
                    .iter()
                    .map(|v| format!("{} ({})", v.id, v.name))
                    .collect();
                Err(CliError::usage(format!(
                    "Multiple vaults available; specify one with '--vault' or RUSTIDIAN_VAULT: {}",
                    ids.join(", ")
                )))
            }
        }
    }

    /// Connects to the resolved backend, resolves the active vault, and opens `Box<dyn VaultBackend>`.
    pub async fn open_active_vault(
        &self,
        explicit_vault: Option<&str>,
    ) -> CliResult<(ConnectedClient, VaultId, Box<dyn VaultBackend>)> {
        let conn = self.connect()?;
        let vault_id = self.resolve_vault_id(&conn, explicit_vault).await?;
        let backend = conn.client.open_vault(&vault_id).await?;
        Ok((conn, vault_id, backend))
    }

    /// Prompts for confirmation on destructive actions unless `--yes` is passed.
    pub fn confirm_destructive(&self, prompt: &str) -> CliResult<()> {
        if self.config.yes {
            return Ok(());
        }
        let response = read_tty_line(&format!("{prompt} [y/N]: "))?;
        let trimmed = response.trim().to_ascii_lowercase();
        if trimmed == "y" || trimmed == "yes" {
            Ok(())
        } else {
            Err(CliError::usage(
                "Aborted. Pass '--yes' to confirm destructive operations non-interactively.",
            ))
        }
    }
}

/// Validates and constructs a non-empty [`VaultPath`].
pub fn parse_vault_path(raw: &str) -> CliResult<VaultPath> {
    VaultPath::new(raw).map_err(|e| CliError::usage(format!("Invalid vault path '{raw}': {e}")))
}

/// Validates and constructs a folder [`VaultPath`] (allowing `""` for root).
pub fn parse_folder_path(raw: &str) -> CliResult<VaultPath> {
    VaultPath::new_folder(raw)
        .map_err(|e| CliError::usage(format!("Invalid folder path '{raw}': {e}")))
}

/// Reads exact bytes from stdin or a local file path.
pub fn read_raw_bytes_from_source(source: &str) -> CliResult<Vec<u8>> {
    if source == "-" {
        let mut buf = Vec::new();
        io::stdin().read_to_end(&mut buf)?;
        Ok(buf)
    } else {
        fs::read(Path::new(source)).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                CliError::not_found(format!("Local file '{source}' not found."))
            } else {
                CliError::internal(format!("Failed to read '{source}': {e}"))
            }
        })
    }
}

/// Reads exact UTF-8 note text from stdin (`-`) or a local file, rejecting invalid UTF-8
/// and NUL bytes locally with exit code `2` without any line-ending or BOM mutation.
pub fn read_exact_utf8_note_bytes(bytes: Vec<u8>) -> CliResult<String> {
    if bytes.contains(&0) {
        return Err(CliError::usage(
            "Note content must not contain NUL (0x00) bytes.",
        ));
    }
    String::from_utf8(bytes)
        .map_err(|e| CliError::usage(format!("Note content must be valid UTF-8: {e}")))
}

/// Reads exact UTF-8 note content from `--content`, `--file`, or positional `-`.
pub fn read_note_payload(
    source: Option<&str>,
    file: Option<&Path>,
    content: Option<&str>,
    stdin_flag: bool,
) -> CliResult<String> {
    let mut provided = 0u8;
    if source.is_some() {
        provided += 1;
    }
    if file.is_some() {
        provided += 1;
    }
    if content.is_some() {
        provided += 1;
    }
    if stdin_flag {
        provided += 1;
    }
    if provided > 1 {
        return Err(CliError::usage(
            "Specify only one content source: positional '-', '--file', '--content', or '--stdin'.",
        ));
    }
    if let Some(text) = content {
        return read_exact_utf8_note_bytes(text.as_bytes().to_vec());
    }
    if let Some(path) = file {
        let bytes = fs::read(path).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                CliError::not_found(format!("Local file '{}' not found.", path.display()))
            } else {
                CliError::internal(format!("Failed to read '{}': {e}", path.display()))
            }
        })?;
        return read_exact_utf8_note_bytes(bytes);
    }
    if stdin_flag || source == Some("-") {
        let bytes = read_raw_bytes_from_source("-")?;
        return read_exact_utf8_note_bytes(bytes);
    }
    if let Some(src) = source {
        let bytes = read_raw_bytes_from_source(src)?;
        return read_exact_utf8_note_bytes(bytes);
    }
    Err(CliError::usage(
        "Missing note content. Pass '-', '--file <path>', or '--content <text>'.",
    ))
}

/// Reads and parses JSON from a local file path or `-` (stdin).
pub fn read_json_source<T: serde::de::DeserializeOwned>(source: &str) -> CliResult<T> {
    let bytes = read_raw_bytes_from_source(source)?;
    serde_json::from_slice(&bytes)
        .map_err(|e| CliError::usage(format!("Invalid JSON in '{source}': {e}")))
}

/// Parses a comma- or whitespace-separated list of [`OAuthScope`] values.
pub fn parse_scopes_csv(raw: &str) -> CliResult<Vec<OAuthScope>> {
    let mut out = Vec::new();
    for token in raw.split(|c: char| c == ',' || c.is_whitespace()) {
        let s = token.trim();
        if s.is_empty() {
            continue;
        }
        let scope = OAuthScope::from_str(s).map_err(|e| CliError::usage(e.to_string()))?;
        if !out.contains(&scope) {
            out.push(scope);
        }
    }
    if out.is_empty() {
        return Err(CliError::usage("At least one OAuth scope is required."));
    }
    Ok(out)
}

/// Reads an interactive line from `/dev/tty` (when available) or stdin.
pub fn read_tty_line(prompt: &str) -> CliResult<String> {
    #[cfg(unix)]
    {
        if let Ok(mut tty_out) = fs::OpenOptions::new().write(true).open("/dev/tty")
            && let Ok(tty_in) = fs::File::open("/dev/tty")
        {
            write!(tty_out, "{prompt}")?;
            tty_out.flush()?;
            let mut reader = io::BufReader::new(tty_in);
            let mut line = String::new();
            reader.read_line(&mut line)?;
            return Ok(line);
        }
    }
    if !io::stdin().is_terminal() {
        return Err(CliError::usage(
            "Interactive confirmation required, but no TTY is attached. Pass '--yes'.",
        ));
    }
    eprint!("{prompt}");
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line)
}

/// Reads a single secret line from stdin (without echoing when on TTY) or trimmed stdin when piped.
pub fn read_secret_from_stdin() -> CliResult<String> {
    let mut buf = String::new();
    io::stdin().read_to_string(&mut buf)?;
    let trimmed = buf.trim_end_matches(['\r', '\n']).to_owned();
    if trimmed.is_empty() {
        return Err(CliError::usage("Expected non-empty secret on stdin."));
    }
    Ok(trimmed)
}

/// Prompts for a password without echo on TTY, or reads from a file descriptor if provided.
pub fn prompt_password(label: &str) -> CliResult<String> {
    rpassword::prompt_password(label)
        .map_err(|e| CliError::usage(format!("Failed to read password: {e}")))
}

/// Reads two newline-delimited passwords (`current\nnew\n`) from a file descriptor (`--password-fd`).
#[cfg(unix)]
pub fn read_passwords_from_fd(fd: i32) -> CliResult<(String, String)> {
    use std::os::unix::io::FromRawFd;
    if fd < 0 {
        return Err(CliError::usage("Invalid --password-fd value."));
    }
    let mut file = unsafe { fs::File::from_raw_fd(fd) };
    let mut content = String::new();
    let res = file.read_to_string(&mut content);
    // Avoid closing stdin/stdout/stderr if caller passed 0/1/2.
    if fd <= 2 {
        std::mem::forget(file);
    }
    res?;
    let mut lines = content.lines();
    let current = lines
        .next()
        .map(ToOwned::to_owned)
        .ok_or_else(|| CliError::usage("--password-fd must contain current and new passwords."))?;
    let new_pw = lines.next().map(ToOwned::to_owned).ok_or_else(|| {
        CliError::usage("--password-fd must contain a second line with the new password.")
    })?;
    Ok((current, new_pw))
}

#[cfg(not(unix))]
pub fn read_passwords_from_fd(_fd: i32) -> CliResult<(String, String)> {
    Err(CliError::capability_unsupported(
        "--password-fd is only supported on Unix platforms.",
    ))
}
