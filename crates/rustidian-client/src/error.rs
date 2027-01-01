//! Unified error types for `rustidian-client`.
//!
//! Both [`crate::local::LocalClient`] and [`crate::remote::RemoteClient`] map
//! domain failures into RFC 9457 [`ProblemDetails`] so callers (GUI, CLI, tests)
//! handle conflicts, locks, authorization, and validation uniformly.

use rustidian_core::crdt::CrdtError;
use rustidian_protocol::{ProblemCode, ProblemDetails, VaultPathError};

/// Unified error returned by all `rustidian-client` traits.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// Structured RFC 9457 error returned by a remote server or synthesized
    /// uniformly by the local backend.
    #[error("{0}")]
    Problem(Box<ProblemDetails>),

    /// Network, TLS, socket, or HTTP transport failure.
    #[error("transport error: {0}")]
    Transport(String),

    /// Local filesystem or storage I/O error.
    #[error("I/O error: {0}")]
    Io(String),

    /// Invalid or unsafe vault path.
    #[error("invalid vault path: {0}")]
    InvalidPath(#[from] VaultPathError),

    /// Operation was cancelled via [`crate::CancellationToken`].
    #[error("operation cancelled")]
    Cancelled,

    /// Wire protocol, serialization, or CRDT framing error.
    #[error("protocol error: {0}")]
    Protocol(String),

    /// Authentication is required or could not be refreshed.
    #[error("authentication required: {0}")]
    AuthRequired(String),
}

impl ClientError {
    /// Wrap an RFC 9457 [`ProblemDetails`] into a [`ClientError`].
    #[must_use]
    pub fn from_problem(problem: ProblemDetails) -> Self {
        Self::Problem(Box::new(problem))
    }

    /// Returns the underlying RFC 9457 problem details if this error is a problem.
    #[must_use]
    pub fn problem(&self) -> Option<&ProblemDetails> {
        match self {
            Self::Problem(p) => Some(p.as_ref()),
            _ => None,
        }
    }

    /// Returns the canonical [`ProblemCode`] if this error carries problem details.
    #[must_use]
    pub fn problem_code(&self) -> Option<ProblemCode> {
        self.problem().map(|p| p.code)
    }

    /// Whether this error represents a `412 Precondition Failed` (`revision_mismatch`).
    #[must_use]
    pub fn is_revision_mismatch(&self) -> bool {
        self.problem_code() == Some(ProblemCode::RevisionMismatch)
    }

    /// Whether this error represents a `423 Locked` advisory lease lock conflict.
    #[must_use]
    pub fn is_locked(&self) -> bool {
        self.problem_code() == Some(ProblemCode::Locked)
    }

    /// Whether this error indicates missing, expired, or invalid credentials.
    #[must_use]
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, Self::AuthRequired(_))
            || self.problem_code() == Some(ProblemCode::Unauthorized)
    }

    /// Whether the backend/server reported `capability_unsupported` or `auth_disabled`.
    #[must_use]
    pub fn is_capability_unsupported(&self) -> bool {
        matches!(
            self.problem_code(),
            Some(ProblemCode::CapabilityUnsupported | ProblemCode::AuthDisabled)
        )
    }

    /// Whether the requested resource was not found (`404 not_found`).
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        self.problem_code() == Some(ProblemCode::NotFound)
    }

    /// Whether the error represents a `409 Conflict` or `collab_limit_reached`.
    #[must_use]
    pub fn is_conflict(&self) -> bool {
        matches!(
            self.problem_code(),
            Some(ProblemCode::Conflict | ProblemCode::CollabLimitReached)
        )
    }

    /// Whether the error represents `403 Forbidden` or `insufficient_scope`.
    #[must_use]
    pub fn is_forbidden(&self) -> bool {
        matches!(
            self.problem_code(),
            Some(ProblemCode::Forbidden | ProblemCode::InsufficientScope)
        )
    }

    /// Map a local `rustidian-core` string error into a uniform RFC 9457 [`ClientError`].
    #[must_use]
    pub fn from_local_error(message: impl Into<String>) -> Self {
        let msg = message.into();
        let lower = msg.to_ascii_lowercase();
        if lower.contains("cancelled") || lower.contains("canceled") {
            return Self::Cancelled;
        }
        if lower.contains("changed outside") {
            return Self::from_problem(ProblemDetails::new(ProblemCode::RevisionMismatch, msg));
        }
        if lower.contains("already exists") {
            return Self::from_problem(ProblemDetails::conflict(msg));
        }
        if lower.contains("no longer exists")
            || lower.contains("does not exist")
            || lower.contains("not found")
        {
            return Self::from_problem(ProblemDetails::not_found(msg));
        }
        if lower.contains("cannot be changed safely")
            || lower.contains("invalid yaml")
            || lower.contains("properties must be")
            || lower.contains("no closing ---")
            || lower.contains("no editable body")
        {
            return Self::from_problem(ProblemDetails::unprocessable_entity(msg));
        }
        if lower.contains("linked ")
            || lower.contains("symlink")
            || lower.contains("must stay inside")
            || lower.contains("choose a")
            || lower.contains("invalid ")
            || lower.contains("cannot move inside itself")
        {
            return Self::from_problem(ProblemDetails::invalid_request(msg));
        }
        Self::from_problem(ProblemDetails::invalid_request(msg))
    }
}

impl From<ProblemDetails> for ClientError {
    fn from(problem: ProblemDetails) -> Self {
        Self::from_problem(problem)
    }
}

impl From<std::io::Error> for ClientError {
    fn from(error: std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::NotFound => {
                Self::from_problem(ProblemDetails::not_found(error.to_string()))
            }
            std::io::ErrorKind::AlreadyExists => {
                Self::from_problem(ProblemDetails::conflict(error.to_string()))
            }
            std::io::ErrorKind::PermissionDenied => {
                Self::from_problem(ProblemDetails::forbidden(error.to_string()))
            }
            _ => Self::Io(error.to_string()),
        }
    }
}

impl From<serde_json::Error> for ClientError {
    fn from(error: serde_json::Error) -> Self {
        Self::Protocol(format!("JSON error: {error}"))
    }
}

impl From<CrdtError> for ClientError {
    fn from(error: CrdtError) -> Self {
        match error {
            CrdtError::UpdateTooLarge { .. } | CrdtError::WalLimitExceeded { .. } => {
                Self::from_problem(ProblemDetails::payload_too_large(error.to_string()))
            }
            CrdtError::InvalidUtf8
            | CrdtError::NulByteRejected
            | CrdtError::OutOfBounds { .. }
            | CrdtError::InvalidCharBoundary { .. }
            | CrdtError::OverlappingEdits => {
                Self::from_problem(ProblemDetails::invalid_request(error.to_string()))
            }
            CrdtError::Io(msg) => Self::Io(msg),
            other => Self::Protocol(other.to_string()),
        }
    }
}
