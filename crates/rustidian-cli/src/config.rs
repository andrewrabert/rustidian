//! Configuration resolution precedence chain (`docs/specs/CLI_SURFACE.md` §2.2),
//! `$XDG_CONFIG_HOME/rustidian/cli.toml`, and read-only `.rustidian` directory hint discovery.

use crate::{
    cli::GlobalArgs,
    error::{CliError, CliResult},
    output::OutputFormat,
};
use rustidian_client::validate_server_url;
use rustidian_protocol::ServerId;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

const MAX_DOT_RUSTIDIAN_BYTES: u64 = 4096;

/// Persisted `$XDG_CONFIG_HOME/rustidian/cli.toml` (version = 1, zero plaintext secrets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliConfigFile {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_format: Option<String>,
    #[serde(default)]
    pub profiles: BTreeMap<String, CliProfile>,
}

const fn default_version() -> u32 {
    1
}

impl Default for CliConfigFile {
    fn default() -> Self {
        Self {
            version: 1,
            active_profile: None,
            default_format: None,
            profiles: BTreeMap::new(),
        }
    }
}

/// Non-secret connection profile stored in `cli.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliProfile {
    pub server: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_vault: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_store: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
}

/// Read-only `.rustidian` directory hint parsed from CWD upward to `$HOME`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirectoryHint {
    pub source_path: Option<PathBuf>,
    pub profile: Option<String>,
    pub server: Option<String>,
    pub vault: Option<String>,
}

/// Resolved XDG directory paths for Rustidian CLI.
#[derive(Clone, Debug)]
pub struct XdgPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
}

impl XdgPaths {
    #[must_use]
    pub fn resolve() -> Self {
        let home = env::var_os("HOME").map(PathBuf::from);

        let config_base = env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".config")))
            .unwrap_or_else(|| PathBuf::from(".config"));

        let data_base = env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".local/share")))
            .unwrap_or_else(|| PathBuf::from(".local/share"));

        let state_base = env::var_os("XDG_STATE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".local/state")))
            .unwrap_or_else(|| PathBuf::from(".local/state"));

        Self {
            config_dir: config_base.join("rustidian"),
            data_dir: data_base.join("rustidian"),
            state_dir: state_base.join("rustidian"),
        }
    }

    #[must_use]
    pub fn cli_toml_path(&self) -> PathBuf {
        self.config_dir.join("cli.toml")
    }
}

/// Loads `$XDG_CONFIG_HOME/rustidian/cli.toml`, returning a default config if missing.
pub fn load_cli_config(paths: &XdgPaths) -> CliResult<CliConfigFile> {
    let path = paths.cli_toml_path();
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(CliError::usage(format!(
                "Refusing to follow symlink at '{}'.",
                path.display()
            )));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CliConfigFile::default());
        }
        Err(e) => return Err(CliError::internal(e.to_string())),
    }
    let raw = fs::read_to_string(&path)?;
    let parsed: CliConfigFile = toml::from_str(&raw)
        .map_err(|e| CliError::usage(format!("Invalid cli.toml at '{}': {e}", path.display())))?;
    Ok(parsed)
}

/// Atomically writes `$XDG_CONFIG_HOME/rustidian/cli.toml` with mode `0600`.
pub fn save_cli_config(paths: &XdgPaths, cfg: &CliConfigFile) -> CliResult {
    let target = paths.cli_toml_path();
    if let Ok(meta) = fs::symlink_metadata(&target)
        && meta.file_type().is_symlink()
    {
        return Err(CliError::usage(format!(
            "Refusing to write to symlink at '{}'.",
            target.display()
        )));
    }
    let mut dir_builder = fs::DirBuilder::new();
    dir_builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir_builder.mode(0o700);
    }
    dir_builder.create(&paths.config_dir)?;

    let body = toml::to_string_pretty(cfg)
        .map_err(|e| CliError::internal(format!("Failed to serialize cli.toml: {e}")))?;

    let mut temp = tempfile::NamedTempFile::new_in(&paths.config_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o600))?;
    }
    temp.write_all(body.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(&target)
        .map_err(|e| CliError::internal(e.error.to_string()))?;
    Ok(())
}

/// Walks upward from `start_dir` (stopping at `$HOME` or filesystem root) looking for a
/// regular non-symlink `.rustidian` file `<= 4 KiB`. Never reads or trusts `token` keys.
pub fn discover_directory_hint(start_dir: &Path, quiet: bool) -> DirectoryHint {
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .and_then(|p| p.canonicalize().ok().or(Some(p)));
    let mut current = start_dir
        .canonicalize()
        .unwrap_or_else(|_| start_dir.to_path_buf());

    loop {
        let candidate = current.join(".rustidian");
        if let Ok(meta) = fs::symlink_metadata(&candidate)
            && !meta.file_type().is_symlink()
            && meta.is_file()
            && meta.len() <= MAX_DOT_RUSTIDIAN_BYTES
            && let Ok(raw) = fs::read_to_string(&candidate)
        {
            return parse_dot_rustidian(&candidate, &raw, quiet);
        }
        if let Some(ref h) = home
            && current == *h
        {
            break;
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent.to_path_buf(),
            _ => break,
        }
    }
    DirectoryHint::default()
}

fn parse_dot_rustidian(path: &Path, raw: &str, quiet: bool) -> DirectoryHint {
    let mut hint = DirectoryHint {
        source_path: Some(path.to_path_buf()),
        ..Default::default()
    };

    if let Ok(table) = raw.parse::<toml::Table>() {
        for forbidden in ["token", "access_token", "refresh_token", "pat", "password"] {
            if table.contains_key(forbidden) && !quiet {
                eprintln!(
                    "Warning: ignoring '{forbidden}' key in '{}' — credentials must not be stored in .rustidian files.",
                    path.display()
                );
            }
        }
        hint.profile = table
            .get("profile")
            .and_then(toml::Value::as_str)
            .map(ToOwned::to_owned);
        hint.server = table
            .get("server")
            .and_then(toml::Value::as_str)
            .map(ToOwned::to_owned);
        hint.vault = table
            .get("vault")
            .and_then(toml::Value::as_str)
            .map(ToOwned::to_owned);
        return hint;
    }

    // Fallback simple key=value line parser in case a user wrote unquoted values.
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim().trim_matches('"').trim_matches('\'').to_owned();
        match key {
            "profile" if !val.is_empty() => hint.profile = Some(val),
            "server" if !val.is_empty() => hint.server = Some(val),
            "vault" if !val.is_empty() => hint.vault = Some(val),
            "token" | "access_token" | "refresh_token" | "pat" | "password" if !quiet => {
                eprintln!(
                    "Warning: ignoring '{key}' key in '{}' — credentials must not be stored in .rustidian files.",
                    path.display()
                );
            }
            _ => {}
        }
    }
    hint
}

/// Resolved target backend after evaluating the full precedence chain.
#[derive(Clone, Debug)]
pub enum ResolvedBackendTarget {
    Local {
        dir: PathBuf,
        #[allow(dead_code)]
        profile_name: Option<String>,
    },
    Remote {
        url: String,
        server_id: ServerId,
        profile_name: Option<String>,
        allow_insecure_http: bool,
    },
    Unresolved,
}

/// Full resolved invocation configuration.
#[derive(Clone, Debug)]
pub struct ResolvedConfig {
    pub xdg: XdgPaths,
    pub cli_toml: CliConfigFile,
    pub target: ResolvedBackendTarget,
    pub vault_selector: Option<String>,
    pub token_override: Option<String>,
    pub format: OutputFormat,
    pub quiet: bool,
    pub verbose: u8,
    #[allow(dead_code)]
    pub no_color: bool,
    pub yes: bool,
    #[allow(dead_code)]
    pub timeout: Duration,
    pub allow_insecure_http: bool,
}

impl ResolvedConfig {
    pub fn resolve(global: &GlobalArgs) -> CliResult<Self> {
        let xdg = XdgPaths::resolve();
        let cli_toml = load_cli_config(&xdg)?;
        let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let hint = discover_directory_hint(&cwd, global.quiet);

        // Output format: CLI (--json / --format) > RUSTIDIAN_FORMAT > cli.toml default_format > text
        let format = if global.json {
            OutputFormat::Json
        } else if let Some(f) = global.format {
            f
        } else if let Ok(env_fmt) = env::var("RUSTIDIAN_FORMAT") {
            OutputFormat::from_env_str(&env_fmt).ok_or_else(|| {
                CliError::usage(format!(
                    "Invalid RUSTIDIAN_FORMAT '{env_fmt}'. Expected text, json, ndjson, or raw."
                ))
            })?
        } else if let Some(ref cfg_fmt) = cli_toml.default_format {
            OutputFormat::from_env_str(cfg_fmt).unwrap_or(OutputFormat::Text)
        } else {
            OutputFormat::Text
        };

        // Token resolution: --token > --token-env > RUSTIDIAN_TOKEN
        let token_override = if let Some(ref tok) = global.token {
            if !global.quiet && std::io::IsTerminal::is_terminal(&std::io::stderr()) {
                eprintln!(
                    "Warning: passing '--token' on the command line may expose secrets in shell history or process listings. Prefer '--token-env' or 'RUSTIDIAN_TOKEN'."
                );
            }
            Some(tok.clone())
        } else if let Some(ref var_name) = global.token_env {
            let val = env::var(var_name).map_err(|_| {
                CliError::usage(format!(
                    "Environment variable '{var_name}' specified by '--token-env' is not set."
                ))
            })?;
            if val.trim().is_empty() {
                return Err(CliError::usage(format!(
                    "Environment variable '{var_name}' specified by '--token-env' is empty."
                )));
            }
            Some(val)
        } else {
            env::var("RUSTIDIAN_TOKEN")
                .ok()
                .filter(|v| !v.trim().is_empty())
        };

        // Target resolution:
        // 1. CLI --local / --server / --profile
        // 2. Env RUSTIDIAN_SERVER / RUSTIDIAN_PROFILE
        // 3. .rustidian hint (server / profile)
        // 4. cli.toml active_profile
        // 5. Env RUSTIDIAN_DEFAULT_VAULT
        // 6. $XDG_DATA_HOME/rustidian/default-vault -> last-vault
        let (target, profile_vault, profile_timeout) =
            resolve_target_and_profile(global, &cli_toml, &hint, &xdg, global.allow_insecure_http)?;

        // Vault selector: --vault > RUSTIDIAN_VAULT > .rustidian vault > profile.default_vault
        let vault_selector = global
            .vault
            .clone()
            .or_else(|| env::var("RUSTIDIAN_VAULT").ok().filter(|v| !v.is_empty()))
            .or(hint.vault)
            .or(profile_vault);

        // Timeout: --timeout > RUSTIDIAN_TIMEOUT > profile.timeout > 30s
        let timeout_str = global
            .timeout
            .clone()
            .or_else(|| env::var("RUSTIDIAN_TIMEOUT").ok().filter(|v| !v.is_empty()))
            .or(profile_timeout);
        let timeout = match timeout_str {
            Some(raw) => parse_duration(&raw)?,
            None => Duration::from_secs(30),
        };

        let no_color = global.no_color
            || env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
            || !std::io::IsTerminal::is_terminal(&std::io::stdout());

        Ok(Self {
            xdg,
            cli_toml,
            target,
            vault_selector,
            token_override,
            format,
            quiet: global.quiet,
            verbose: global.verbose,
            no_color,
            yes: global.yes,
            timeout,
            allow_insecure_http: global.allow_insecure_http,
        })
    }
}

fn resolve_target_and_profile(
    global: &GlobalArgs,
    cli_toml: &CliConfigFile,
    hint: &DirectoryHint,
    xdg: &XdgPaths,
    allow_insecure_http: bool,
) -> CliResult<(ResolvedBackendTarget, Option<String>, Option<String>)> {
    if let Some(ref local_dir) = global.local {
        return Ok((
            ResolvedBackendTarget::Local {
                dir: local_dir.clone(),
                profile_name: None,
            },
            None,
            None,
        ));
    }

    if let Some(ref raw_server) = global.server {
        let target = parse_server_spec(raw_server, None, allow_insecure_http)?;
        return Ok((target, None, None));
    }

    if let Some(ref profile_name) = global.profile {
        let prof = cli_toml.profiles.get(profile_name).ok_or_else(|| {
            CliError::not_found(format!(
                "Profile '{profile_name}' not found in '{}'.",
                xdg.cli_toml_path().display()
            ))
        })?;
        let target = parse_server_spec(&prof.server, Some(profile_name), allow_insecure_http)?;
        return Ok((target, prof.default_vault.clone(), prof.timeout.clone()));
    }

    if let Ok(env_server) = env::var("RUSTIDIAN_SERVER")
        && !env_server.trim().is_empty()
    {
        let target = parse_server_spec(&env_server, None, allow_insecure_http)?;
        return Ok((target, None, None));
    }

    if let Ok(env_profile) = env::var("RUSTIDIAN_PROFILE")
        && !env_profile.trim().is_empty()
    {
        let prof = cli_toml.profiles.get(&env_profile).ok_or_else(|| {
            CliError::not_found(format!(
                "Profile '{env_profile}' (from RUSTIDIAN_PROFILE) not found in '{}'.",
                xdg.cli_toml_path().display()
            ))
        })?;
        let target = parse_server_spec(&prof.server, Some(&env_profile), allow_insecure_http)?;
        return Ok((target, prof.default_vault.clone(), prof.timeout.clone()));
    }

    if let Some(ref hint_server) = hint.server {
        let target = parse_server_spec(hint_server, None, allow_insecure_http)?;
        return Ok((target, None, None));
    }

    if let Some(ref hint_profile) = hint.profile
        && let Some(prof) = cli_toml.profiles.get(hint_profile)
    {
        let target = parse_server_spec(&prof.server, Some(hint_profile), allow_insecure_http)?;
        return Ok((target, prof.default_vault.clone(), prof.timeout.clone()));
    }

    if let Some(ref active_name) = cli_toml.active_profile
        && let Some(prof) = cli_toml.profiles.get(active_name)
    {
        let target = parse_server_spec(&prof.server, Some(active_name), allow_insecure_http)?;
        return Ok((target, prof.default_vault.clone(), prof.timeout.clone()));
    }

    // Local Embedded default vault fallbacks
    if let Ok(env_default_vault) = env::var("RUSTIDIAN_DEFAULT_VAULT")
        && !env_default_vault.trim().is_empty()
    {
        return Ok((
            ResolvedBackendTarget::Local {
                dir: PathBuf::from(env_default_vault),
                profile_name: None,
            },
            None,
            None,
        ));
    }

    for marker in ["default-vault", "last-vault"] {
        let path = xdg.data_dir.join(marker);
        if let Ok(raw) = fs::read_to_string(&path)
            && let Some(first_line) = raw.lines().next().map(str::trim).filter(|s| !s.is_empty())
        {
            let candidate = PathBuf::from(first_line);
            if candidate.is_dir() {
                return Ok((
                    ResolvedBackendTarget::Local {
                        dir: candidate,
                        profile_name: None,
                    },
                    None,
                    None,
                ));
            }
        }
    }

    Ok((ResolvedBackendTarget::Unresolved, None, None))
}

/// Parses a `--server` / profile `server` target (`local://<dir>`, `https://...`, `http://...`, `unix:///...`).
pub fn parse_server_spec(
    raw: &str,
    profile_name: Option<&str>,
    allow_insecure_http: bool,
) -> CliResult<ResolvedBackendTarget> {
    let trimmed = raw.trim();
    if let Some(dir_str) = trimmed.strip_prefix("local://") {
        if dir_str.is_empty() {
            return Err(CliError::usage(
                "local:// URL must specify a directory path.",
            ));
        }
        return Ok(ResolvedBackendTarget::Local {
            dir: PathBuf::from(dir_str),
            profile_name: profile_name.map(ToOwned::to_owned),
        });
    }

    // Validate remote URL with `rustidian_client::validate_server_url` (fail-closed plaintext HTTP guard).
    let validated = validate_server_url(trimmed, allow_insecure_http, false)?;
    let server_id = server_id_for_target(profile_name, &validated.normalized);
    Ok(ResolvedBackendTarget::Remote {
        url: validated.normalized,
        server_id,
        profile_name: profile_name.map(ToOwned::to_owned),
        allow_insecure_http,
    })
}

/// Computes a deterministic [`ServerId`] used as the credential-store key for a profile/origin.
#[must_use]
pub fn server_id_for_target(profile_name: Option<&str>, normalized_url: &str) -> ServerId {
    match profile_name {
        Some(name) => ServerId::new(format!("{name}@{normalized_url}")),
        None => ServerId::new(format!("direct@{normalized_url}")),
    }
}

/// Parses duration strings like `500ms`, `15s`, `2m`, `1h`.
pub fn parse_duration(raw: &str) -> CliResult<Duration> {
    let s = raw.trim();
    if let Some(num) = s.strip_suffix("ms") {
        let val: u64 = num
            .parse()
            .map_err(|_| CliError::usage(format!("Invalid duration '{raw}'.")))?;
        return Ok(Duration::from_millis(val));
    }
    if let Some(num) = s.strip_suffix('s') {
        let val: u64 = num
            .parse()
            .map_err(|_| CliError::usage(format!("Invalid duration '{raw}'.")))?;
        return Ok(Duration::from_secs(val));
    }
    if let Some(num) = s.strip_suffix('m') {
        let val: u64 = num
            .parse()
            .map_err(|_| CliError::usage(format!("Invalid duration '{raw}'.")))?;
        return Ok(Duration::from_secs(val.saturating_mul(60)));
    }
    if let Some(num) = s.strip_suffix('h') {
        let val: u64 = num
            .parse()
            .map_err(|_| CliError::usage(format!("Invalid duration '{raw}'.")))?;
        return Ok(Duration::from_secs(val.saturating_mul(3600)));
    }
    if let Ok(secs) = s.parse::<u64>() {
        return Ok(Duration::from_secs(secs));
    }
    Err(CliError::usage(format!(
        "Invalid duration '{raw}'. Examples: 500ms, 15s, 2m."
    )))
}
