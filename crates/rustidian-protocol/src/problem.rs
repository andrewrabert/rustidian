//! RFC 9457 Problem Details (`application/problem+json`) and canonical error codes.

use crate::ids::{OAuthScope, Revision, UserId, VaultPath};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Canonical media type for RFC 9457 error responses.
pub const PROBLEM_JSON_CONTENT_TYPE: &str = "application/problem+json";

/// All 17 canonical machine-readable error codes defined in `openapi.yaml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemCode {
    InvalidRequest,
    Unauthorized,
    InsufficientScope,
    Forbidden,
    NotFound,
    Conflict,
    CollabLimitReached,
    RevisionMismatch,
    PayloadTooLarge,
    UnsupportedMediaType,
    UnprocessableEntity,
    Locked,
    RateLimited,
    AuthDisabled,
    CapabilityUnsupported,
    InternalError,
    ServiceUnavailable,
}

impl ProblemCode {
    pub const ALL: &'static [Self] = &[
        Self::InvalidRequest,
        Self::Unauthorized,
        Self::InsufficientScope,
        Self::Forbidden,
        Self::NotFound,
        Self::Conflict,
        Self::CollabLimitReached,
        Self::RevisionMismatch,
        Self::PayloadTooLarge,
        Self::UnsupportedMediaType,
        Self::UnprocessableEntity,
        Self::Locked,
        Self::RateLimited,
        Self::AuthDisabled,
        Self::CapabilityUnsupported,
        Self::InternalError,
        Self::ServiceUnavailable,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::Unauthorized => "unauthorized",
            Self::InsufficientScope => "insufficient_scope",
            Self::Forbidden => "forbidden",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::CollabLimitReached => "collab_limit_reached",
            Self::RevisionMismatch => "revision_mismatch",
            Self::PayloadTooLarge => "payload_too_large",
            Self::UnsupportedMediaType => "unsupported_media_type",
            Self::UnprocessableEntity => "unprocessable_entity",
            Self::Locked => "locked",
            Self::RateLimited => "rate_limited",
            Self::AuthDisabled => "auth_disabled",
            Self::CapabilityUnsupported => "capability_unsupported",
            Self::InternalError => "internal_error",
            Self::ServiceUnavailable => "service_unavailable",
        }
    }

    #[must_use]
    pub const fn default_status(self) -> u16 {
        match self {
            Self::InvalidRequest => 400,
            Self::Unauthorized => 401,
            Self::InsufficientScope | Self::Forbidden => 403,
            Self::NotFound => 404,
            Self::Conflict | Self::CollabLimitReached => 409,
            Self::RevisionMismatch => 412,
            Self::PayloadTooLarge => 413,
            Self::UnsupportedMediaType => 415,
            Self::UnprocessableEntity => 422,
            Self::Locked => 423,
            Self::RateLimited => 429,
            Self::InternalError => 500,
            Self::AuthDisabled | Self::CapabilityUnsupported => 501,
            Self::ServiceUnavailable => 503,
        }
    }

    #[must_use]
    pub const fn default_title(self) -> &'static str {
        match self {
            Self::InvalidRequest => "Invalid request",
            Self::Unauthorized => "Unauthorized",
            Self::InsufficientScope => "Insufficient scope",
            Self::Forbidden => "Forbidden",
            Self::NotFound => "Resource not found",
            Self::Conflict => "Conflict",
            Self::CollabLimitReached => "Collaborative editor limit reached",
            Self::RevisionMismatch => "Precondition failed",
            Self::PayloadTooLarge => "Payload too large",
            Self::UnsupportedMediaType => "Unsupported media type",
            Self::UnprocessableEntity => "Unprocessable entity",
            Self::Locked => "Resource locked",
            Self::RateLimited => "Too many requests",
            Self::AuthDisabled => "Authentication is disabled",
            Self::CapabilityUnsupported => "Capability unsupported",
            Self::InternalError => "Internal server error",
            Self::ServiceUnavailable => "Service unavailable",
        }
    }

    #[must_use]
    pub const fn problem_type_uri(self) -> &'static str {
        match self {
            Self::InvalidRequest => "https://rustidian.dev/problems/invalid-request",
            Self::Unauthorized => "https://rustidian.dev/problems/unauthorized",
            Self::InsufficientScope => "https://rustidian.dev/problems/insufficient-scope",
            Self::Forbidden => "https://rustidian.dev/problems/forbidden",
            Self::NotFound => "https://rustidian.dev/problems/not-found",
            Self::Conflict => "https://rustidian.dev/problems/conflict",
            Self::CollabLimitReached => "https://rustidian.dev/problems/collab-limit-reached",
            Self::RevisionMismatch => "https://rustidian.dev/problems/revision-mismatch",
            Self::PayloadTooLarge => "https://rustidian.dev/problems/payload-too-large",
            Self::UnsupportedMediaType => "https://rustidian.dev/problems/unsupported-media-type",
            Self::UnprocessableEntity => "https://rustidian.dev/problems/unprocessable-entity",
            Self::Locked => "https://rustidian.dev/problems/locked",
            Self::RateLimited => "https://rustidian.dev/problems/rate-limited",
            Self::AuthDisabled => "https://rustidian.dev/problems/auth-disabled",
            Self::CapabilityUnsupported => "https://rustidian.dev/problems/capability-unsupported",
            Self::InternalError => "https://rustidian.dev/problems/internal-error",
            Self::ServiceUnavailable => "https://rustidian.dev/problems/service-unavailable",
        }
    }
}

impl fmt::Display for ProblemCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Summary of the blocking advisory lease lock embedded in `423 Locked` problem responses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedResourceInfo {
    pub lock_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<VaultPath>,
    pub owner_user_id: UserId,
    pub owner_display_name: String,
    pub expires_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// RFC 9457 Problem Details payload with Rustidian-specific structured extensions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProblemDetails {
    #[serde(rename = "type")]
    pub problem_type: String,
    pub title: String,
    pub status: u16,
    pub code: ProblemCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_scopes: Option<Vec<OAuthScope>>,

    // --- RevisionMismatchProblem (412 Precondition Failed) extensions ---
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_revision: Option<Revision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_collab_session: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_editors_count: Option<u32>,

    // --- LockedProblem (423 Locked) extensions ---
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock: Option<LockedResourceInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_user_id: Option<UserId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<VaultPath>,

    /// Arbitrary additional RFC 9457 extension members.
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extensions: BTreeMap<String, serde_json::Value>,
}

impl ProblemDetails {
    #[must_use]
    pub fn new(code: ProblemCode, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        Self {
            problem_type: code.problem_type_uri().to_owned(),
            title: code.default_title().to_owned(),
            status: code.default_status(),
            code,
            detail: (!detail.is_empty()).then_some(detail),
            instance: None,
            request_id: None,
            required_scopes: None,
            current_revision: None,
            current_sha256: None,
            modified_at: None,
            active_collab_session: None,
            active_editors_count: None,
            lock: None,
            lock_id: None,
            owner_user_id: None,
            owner_display_name: None,
            expires_at: None,
            reason: None,
            path: None,
            extensions: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn invalid_request(detail: impl Into<String>) -> Self {
        Self::new(ProblemCode::InvalidRequest, detail)
    }

    #[must_use]
    pub fn unauthorized(detail: impl Into<String>) -> Self {
        Self::new(ProblemCode::Unauthorized, detail)
    }

    #[must_use]
    pub fn insufficient_scope(detail: impl Into<String>, required_scopes: Vec<OAuthScope>) -> Self {
        let mut problem = Self::new(ProblemCode::InsufficientScope, detail);
        problem.required_scopes = Some(required_scopes);
        problem
    }

    #[must_use]
    pub fn forbidden(detail: impl Into<String>) -> Self {
        Self::new(ProblemCode::Forbidden, detail)
    }

    #[must_use]
    pub fn not_found(detail: impl Into<String>) -> Self {
        Self::new(ProblemCode::NotFound, detail)
    }

    #[must_use]
    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::new(ProblemCode::Conflict, detail)
    }

    #[must_use]
    pub fn collab_limit_reached(detail: impl Into<String>) -> Self {
        Self::new(ProblemCode::CollabLimitReached, detail)
    }

    #[must_use]
    pub fn revision_mismatch(
        detail: impl Into<String>,
        current_revision: Revision,
        current_sha256: impl Into<String>,
        modified_at: DateTime<Utc>,
    ) -> Self {
        let mut problem = Self::new(ProblemCode::RevisionMismatch, detail);
        problem.current_revision = Some(current_revision);
        problem.current_sha256 = Some(current_sha256.into());
        problem.modified_at = Some(modified_at);
        problem
    }

    #[must_use]
    pub fn with_collab_session(mut self, active: bool, active_editors_count: u32) -> Self {
        self.active_collab_session = Some(active);
        self.active_editors_count = Some(active_editors_count);
        self
    }

    #[must_use]
    pub fn payload_too_large(detail: impl Into<String>) -> Self {
        Self::new(ProblemCode::PayloadTooLarge, detail)
    }

    #[must_use]
    pub fn unsupported_media_type(detail: impl Into<String>) -> Self {
        Self::new(ProblemCode::UnsupportedMediaType, detail)
    }

    #[must_use]
    pub fn unprocessable_entity(detail: impl Into<String>) -> Self {
        Self::new(ProblemCode::UnprocessableEntity, detail)
    }

    #[must_use]
    pub fn locked(detail: impl Into<String>, info: LockedResourceInfo) -> Self {
        let mut problem = Self::new(ProblemCode::Locked, detail);
        problem.lock_id = Some(info.lock_id.clone());
        problem.owner_user_id = Some(info.owner_user_id.clone());
        problem.owner_display_name = Some(info.owner_display_name.clone());
        problem.expires_at = Some(info.expires_at);
        problem.reason = info.reason.clone();
        problem.path = info.path.clone();
        problem.lock = Some(info);
        problem
    }

    #[must_use]
    pub fn rate_limited(detail: impl Into<String>) -> Self {
        Self::new(ProblemCode::RateLimited, detail)
    }

    #[must_use]
    pub fn auth_disabled(detail: impl Into<String>) -> Self {
        Self::new(ProblemCode::AuthDisabled, detail)
    }

    #[must_use]
    pub fn capability_unsupported(detail: impl Into<String>) -> Self {
        Self::new(ProblemCode::CapabilityUnsupported, detail)
    }

    #[must_use]
    pub fn internal_error(detail: impl Into<String>) -> Self {
        Self::new(ProblemCode::InternalError, detail)
    }

    #[must_use]
    pub fn service_unavailable(detail: impl Into<String>) -> Self {
        Self::new(ProblemCode::ServiceUnavailable, detail)
    }

    #[must_use]
    pub fn with_instance(mut self, instance: impl Into<String>) -> Self {
        self.instance = Some(instance.into());
        self
    }

    #[must_use]
    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = Some(request_id.into());
        self
    }

    #[must_use]
    pub fn with_extension(mut self, key: impl Into<String>, value: serde_json::Value) -> Self {
        self.extensions.insert(key.into(), value);
        self
    }
}

impl fmt::Display for ProblemDetails {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.detail {
            Some(detail) => write!(
                f,
                "{} ({}, {}): {}",
                self.title, self.status, self.code, detail
            ),
            None => write!(f, "{} ({}, {})", self.title, self.status, self.code),
        }
    }
}

impl std::error::Error for ProblemDetails {}
