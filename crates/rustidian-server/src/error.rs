//! RFC 9457 `application/problem+json` and OAuth 2.1 error responses.

use axum::{
    Json,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use rustidian_core::crdt::CrdtError;
use rustidian_protocol::{
    OAuthErrorCode, OAuthErrorResponse, PROBLEM_JSON_CONTENT_TYPE, ProblemCode, ProblemDetails,
    VaultPathError,
};
use std::fmt;

/// Server startup or fatal runtime error.
#[derive(Debug)]
pub struct ServerError(pub String);

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ServerError {}

impl From<String> for ServerError {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<std::io::Error> for ServerError {
    fn from(err: std::io::Error) -> Self {
        Self(err.to_string())
    }
}

/// RFC 9457 Problem Details HTTP error with optional `WWW-Authenticate` and `Retry-After` headers.
#[derive(Clone, Debug)]
pub struct ApiError {
    pub problem: Box<ProblemDetails>,
    pub www_authenticate: Option<String>,
    pub retry_after: Option<u64>,
}

impl ApiError {
    #[must_use]
    pub fn new(problem: ProblemDetails) -> Self {
        Self {
            problem: Box::new(problem),
            www_authenticate: None,
            retry_after: None,
        }
    }

    #[must_use]
    pub fn with_www_authenticate(mut self, header: impl Into<String>) -> Self {
        self.www_authenticate = Some(header.into());
        self
    }

    #[must_use]
    pub fn with_retry_after(mut self, seconds: u64) -> Self {
        self.retry_after = Some(seconds);
        self
    }

    #[must_use]
    pub fn invalid_request(detail: impl Into<String>) -> Self {
        Self::new(ProblemDetails::invalid_request(detail))
    }

    #[must_use]
    pub fn unauthorized(detail: impl Into<String>) -> Self {
        Self::new(ProblemDetails::unauthorized(detail))
    }

    #[must_use]
    pub fn forbidden(detail: impl Into<String>) -> Self {
        Self::new(ProblemDetails::forbidden(detail))
    }

    #[must_use]
    pub fn not_found(detail: impl Into<String>) -> Self {
        Self::new(ProblemDetails::not_found(detail))
    }

    #[must_use]
    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::new(ProblemDetails::conflict(detail))
    }

    #[must_use]
    pub fn unprocessable(detail: impl Into<String>) -> Self {
        Self::new(ProblemDetails::unprocessable_entity(detail))
    }

    #[must_use]
    pub fn payload_too_large(detail: impl Into<String>) -> Self {
        Self::new(ProblemDetails::payload_too_large(detail))
    }

    #[must_use]
    pub fn auth_disabled(detail: impl Into<String>) -> Self {
        Self::new(ProblemDetails::auth_disabled(detail))
    }

    #[must_use]
    pub fn capability_unsupported(detail: impl Into<String>) -> Self {
        Self::new(ProblemDetails::capability_unsupported(detail))
    }

    #[must_use]
    pub fn internal(detail: impl Into<String>) -> Self {
        Self::new(ProblemDetails::internal_error(detail))
    }

    #[must_use]
    pub fn from_core_error(err: impl fmt::Display) -> Self {
        let msg = err.to_string();
        let lower = msg.to_ascii_lowercase();
        let code = if lower.contains("not found") || lower.contains("no such file") {
            ProblemCode::NotFound
        } else if lower.contains("already exists") || lower.contains("conflict") {
            ProblemCode::Conflict
        } else if lower.contains("anchor")
            || lower.contains("alias")
            || lower.contains("flow")
            || lower.contains("duplicate key")
            || lower.contains("frontmatter")
            || lower.contains("yaml")
        {
            ProblemCode::UnprocessableEntity
        } else if lower.contains("invalid")
            || lower.contains("symlink")
            || lower.contains("outside")
            || lower.contains("nul")
        {
            ProblemCode::InvalidRequest
        } else {
            ProblemCode::InternalError
        };
        Self::new(ProblemDetails::new(code, msg))
    }
}

impl From<ProblemDetails> for ApiError {
    fn from(problem: ProblemDetails) -> Self {
        Self::new(problem)
    }
}

impl From<Box<ProblemDetails>> for ApiError {
    fn from(problem: Box<ProblemDetails>) -> Self {
        Self {
            problem,
            www_authenticate: None,
            retry_after: None,
        }
    }
}

impl From<VaultPathError> for ApiError {
    fn from(err: VaultPathError) -> Self {
        Self::invalid_request(err.to_string())
    }
}

impl From<CrdtError> for ApiError {
    fn from(err: CrdtError) -> Self {
        match &err {
            CrdtError::UpdateTooLarge { .. } | CrdtError::TooManyOps { .. } => {
                Self::payload_too_large(err.to_string())
            }
            CrdtError::OutOfBounds { .. }
            | CrdtError::InvalidCharBoundary { .. }
            | CrdtError::OverlappingEdits => Self::unprocessable(err.to_string()),
            _ => Self::invalid_request(err.to_string()),
        }
    }
}

impl From<std::io::Error> for ApiError {
    fn from(err: std::io::Error) -> Self {
        match err.kind() {
            std::io::ErrorKind::NotFound => Self::not_found("Requested resource was not found."),
            std::io::ErrorKind::AlreadyExists => Self::conflict("Resource already exists."),
            std::io::ErrorKind::PermissionDenied => {
                Self::forbidden("Filesystem permission denied.")
            }
            _ => Self::internal("Unexpected storage I/O error."),
        }
    }
}

impl From<serde_json::Error> for ApiError {
    fn from(err: serde_json::Error) -> Self {
        Self::invalid_request(format!("Invalid JSON payload: {err}"))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.problem.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(PROBLEM_JSON_CONTENT_TYPE),
        );
        if let Some(www) = self.www_authenticate
            && let Ok(val) = HeaderValue::from_str(&www)
        {
            headers.insert(header::WWW_AUTHENTICATE, val);
        }
        if let Some(secs) = self.retry_after
            && let Ok(val) = HeaderValue::from_str(&secs.to_string())
        {
            headers.insert(header::RETRY_AFTER, val);
        }
        let body = serde_json::to_vec(&self.problem).unwrap_or_else(|_| b"{}".to_vec());
        (status, headers, body).into_response()
    }
}

/// OAuth 2.1 error response (`application/json`, `Cache-Control: no-store`, `Pragma: no-cache`).
#[derive(Clone, Debug)]
pub struct OAuthApiError {
    pub status: StatusCode,
    pub body: OAuthErrorResponse,
}

impl OAuthApiError {
    #[must_use]
    pub fn new(status: StatusCode, error: OAuthErrorCode, desc: impl Into<String>) -> Self {
        Self {
            status,
            body: OAuthErrorResponse {
                error,
                error_description: Some(desc.into()),
                error_uri: None,
            },
        }
    }

    #[must_use]
    pub fn invalid_request(desc: impl Into<String>) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            OAuthErrorCode::InvalidRequest,
            desc,
        )
    }

    #[must_use]
    pub fn invalid_client(desc: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            OAuthErrorCode::InvalidClient,
            desc,
        )
    }

    #[must_use]
    pub fn invalid_grant(desc: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, OAuthErrorCode::InvalidGrant, desc)
    }

    #[must_use]
    pub fn unsupported_grant_type(desc: impl Into<String>) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            OAuthErrorCode::UnsupportedGrantType,
            desc,
        )
    }

    #[must_use]
    pub fn invalid_target(desc: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, OAuthErrorCode::InvalidTarget, desc)
    }

    #[must_use]
    pub fn invalid_scope(desc: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, OAuthErrorCode::InvalidScope, desc)
    }
}

impl IntoResponse for OAuthApiError {
    fn into_response(self) -> Response {
        let mut headers = HeaderMap::new();
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
        (self.status, headers, Json(self.body)).into_response()
    }
}

pub type ApiResult<T> = Result<T, ApiError>;
