//! Canonical CLI exit codes (`docs/specs/CLI_SURFACE.md` §3.5) and error rendering.

use rustidian_client::ClientError;
use rustidian_protocol::{ProblemCode, ProblemDetails, VaultPathError};
use std::fmt;

/// Exit codes mandated by `docs/specs/CLI_SURFACE.md` §3.5.
pub mod exit_code {
    pub const OK: i32 = 0;
    pub const INTERNAL_ERROR: i32 = 1;
    pub const USAGE_OR_VALIDATION: i32 = 2;
    pub const UNAUTHORIZED: i32 = 3;
    pub const FORBIDDEN: i32 = 4;
    pub const NOT_FOUND: i32 = 5;
    pub const CONFLICT: i32 = 6;
    pub const CAPABILITY_UNSUPPORTED: i32 = 7;
    pub const RATE_LIMITED: i32 = 8;
    pub const TRANSPORT_UNAVAILABLE: i32 = 9;
    pub const INTERRUPTED: i32 = 130;
}

/// Unified CLI error mapped deterministically to exit codes and stderr diagnostics.
#[derive(Debug)]
pub struct CliError {
    pub exit_code: i32,
    pub problem: Box<ProblemDetails>,
    pub extra_hint: Option<String>,
}

impl CliError {
    #[must_use]
    pub fn from_problem(problem: ProblemDetails) -> Self {
        let code = exit_code_for_problem_code(problem.code);
        Self {
            exit_code: code,
            problem: Box::new(problem),
            extra_hint: None,
        }
    }

    #[must_use]
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.extra_hint = Some(hint.into());
        self
    }

    #[must_use]
    pub fn usage(detail: impl Into<String>) -> Self {
        Self::from_problem(ProblemDetails::invalid_request(detail))
    }

    #[must_use]
    pub fn not_found(detail: impl Into<String>) -> Self {
        Self::from_problem(ProblemDetails::not_found(detail))
    }

    #[must_use]
    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::from_problem(ProblemDetails::conflict(detail))
    }

    #[must_use]
    pub fn forbidden(detail: impl Into<String>) -> Self {
        Self::from_problem(ProblemDetails::forbidden(detail))
    }

    #[must_use]
    pub fn unauthorized(detail: impl Into<String>) -> Self {
        Self::from_problem(ProblemDetails::unauthorized(detail))
    }

    #[must_use]
    pub fn capability_unsupported(detail: impl Into<String>) -> Self {
        Self::from_problem(ProblemDetails::capability_unsupported(detail))
    }

    #[must_use]
    pub fn auth_disabled(detail: impl Into<String>) -> Self {
        Self::from_problem(ProblemDetails::auth_disabled(detail))
    }

    #[must_use]
    pub fn transport(detail: impl Into<String>) -> Self {
        Self::from_problem(ProblemDetails::service_unavailable(detail))
    }

    #[must_use]
    pub fn internal(detail: impl Into<String>) -> Self {
        Self::from_problem(ProblemDetails::internal_error(detail))
    }

    #[must_use]
    pub fn interrupted() -> Self {
        Self {
            exit_code: exit_code::INTERRUPTED,
            problem: Box::new(ProblemDetails::new(
                ProblemCode::InternalError,
                "Interrupted by signal.",
            )),
            extra_hint: None,
        }
    }

    /// Renders this error to `stderr`:
    /// - When `json_mode` is true, prints the structured RFC 9457 `ProblemDetails` JSON object.
    /// - Otherwise, prints a concise human diagnostic with actionable hints for
    ///   `412` (`active_collab_session`), `403` (`required_scopes`), `423` (`locked`),
    ///   and `429` (`Retry-After`).
    pub fn render_stderr(&self, json_mode: bool) {
        if self.exit_code == exit_code::INTERRUPTED {
            return;
        }
        if json_mode {
            if let Ok(text) = serde_json::to_string_pretty(&self.problem) {
                eprintln!("{text}");
            } else {
                eprintln!("{{\"code\":\"internal_error\",\"status\":500}}");
            }
            return;
        }

        let detail = self
            .problem
            .detail
            .as_deref()
            .unwrap_or(&self.problem.title);
        eprintln!(
            "Error ({} {}): {}",
            self.problem.status, self.problem.code, detail
        );

        // 412 revision_mismatch hints (especially live collab rooms)
        if self.problem.code == ProblemCode::RevisionMismatch {
            if let Some(ref rev) = self.problem.current_revision {
                eprintln!("  current_revision: {rev}");
            }
            if let Some(modified) = self.problem.modified_at {
                eprintln!("  modified_at: {modified}");
            }
            if self.problem.active_collab_session == Some(true) {
                let editors = self.problem.active_editors_count.unwrap_or(0);
                eprintln!(
                    "  Conflict (412 revision_mismatch): live collaborative session active \
                     (active_collab_session=true, active_editors_count={editors}). \
                     Retry with 'rustidian-cli note patch', 'rustidian-cli note edit --merge crdt', \
                     or '--on-conflict copy'."
                );
            }
        }

        // 403 insufficient_scope hints
        if let Some(ref scopes) = self.problem.required_scopes
            && !scopes.is_empty()
        {
            let list: Vec<&str> = scopes.iter().map(|s| s.as_str()).collect();
            eprintln!("  required_scopes: {}", list.join(", "));
        }

        // 423 locked hints
        if self.problem.code == ProblemCode::Locked {
            let owner = self
                .problem
                .owner_display_name
                .as_deref()
                .or_else(|| {
                    self.problem
                        .lock
                        .as_ref()
                        .map(|l| l.owner_display_name.as_str())
                })
                .unwrap_or("another user");
            let lock_id = self
                .problem
                .lock_id
                .as_deref()
                .or_else(|| self.problem.lock.as_ref().map(|l| l.lock_id.as_str()));
            let expires = self
                .problem
                .expires_at
                .or_else(|| self.problem.lock.as_ref().map(|l| l.expires_at));
            let mut parts = vec![format!("locked by {owner}")];
            if let Some(lid) = lock_id {
                parts.push(format!("lock_id={lid}"));
            }
            if let Some(exp) = expires {
                parts.push(format!("expires_at={exp}"));
            }
            eprintln!(
                "  Hint: {} — pass '--lock-id <LOCK_ID>' if you hold the lease, wait for expiry, \
                 or use 'rustidian-cli lock release --force'.",
                parts.join(", ")
            );
        }

        // 429 rate_limited Retry-After hints
        if self.problem.code == ProblemCode::RateLimited
            && let Some(retry) = self
                .problem
                .extensions
                .get("retry_after")
                .or_else(|| self.problem.extensions.get("retry_after_seconds"))
        {
            eprintln!("  Retry-After: {retry}s");
        }

        if let Some(ref hint) = self.extra_hint {
            eprintln!("  Hint: {hint}");
        }
    }
}

#[must_use]
pub const fn exit_code_for_problem_code(code: ProblemCode) -> i32 {
    match code {
        ProblemCode::InvalidRequest
        | ProblemCode::PayloadTooLarge
        | ProblemCode::UnsupportedMediaType
        | ProblemCode::UnprocessableEntity => exit_code::USAGE_OR_VALIDATION,
        ProblemCode::Unauthorized => exit_code::UNAUTHORIZED,
        ProblemCode::Forbidden | ProblemCode::InsufficientScope => exit_code::FORBIDDEN,
        ProblemCode::NotFound => exit_code::NOT_FOUND,
        ProblemCode::Conflict
        | ProblemCode::CollabLimitReached
        | ProblemCode::RevisionMismatch
        | ProblemCode::Locked => exit_code::CONFLICT,
        ProblemCode::AuthDisabled | ProblemCode::CapabilityUnsupported => {
            exit_code::CAPABILITY_UNSUPPORTED
        }
        ProblemCode::RateLimited => exit_code::RATE_LIMITED,
        ProblemCode::ServiceUnavailable => exit_code::TRANSPORT_UNAVAILABLE,
        ProblemCode::InternalError => exit_code::INTERNAL_ERROR,
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.problem)
    }
}

impl std::error::Error for CliError {}

impl From<ClientError> for CliError {
    fn from(err: ClientError) -> Self {
        match err {
            ClientError::Problem(problem) => Self::from_problem(*problem),
            ClientError::Transport(msg) => Self::transport(msg),
            ClientError::Io(msg) => Self::internal(msg),
            ClientError::InvalidPath(e) => Self::usage(e.to_string()),
            ClientError::Cancelled => Self::interrupted(),
            ClientError::Protocol(msg) => Self::internal(msg),
            ClientError::AuthRequired(msg) => Self::unauthorized(msg),
        }
    }
}

impl From<VaultPathError> for CliError {
    fn from(err: VaultPathError) -> Self {
        Self::usage(err.to_string())
    }
}

impl From<std::io::Error> for CliError {
    fn from(err: std::io::Error) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<serde_json::Error> for CliError {
    fn from(err: serde_json::Error) -> Self {
        Self::usage(format!("Invalid JSON: {err}"))
    }
}

pub type CliResult<T = ()> = Result<T, CliError>;
