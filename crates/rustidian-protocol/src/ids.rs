//! Typed identifiers, validated vault paths, concurrency tokens, and RBAC/OAuth enums.

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::fmt;
use std::str::FromStr;

/// Sentinel server identifier for Mode 1 (Local Embedded).
pub const LOCAL_SERVER_ID: &str = "local";

/// Stable identifier for a configured backend endpoint.
///
/// For Mode 1 (Local Embedded) this is the deterministic sentinel [`ServerId::local`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ServerId(pub String);

impl ServerId {
    #[must_use]
    pub fn local() -> Self {
        Self(LOCAL_SERVER_ID.to_owned())
    }

    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[must_use]
    pub fn is_local(&self) -> bool {
        self.0 == LOCAL_SERVER_ID
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ServerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for ServerId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<String> for ServerId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for ServerId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Stable identifier for a vault within a server (URL-safe slug or UUID).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct VaultId(pub String);

impl VaultId {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Validates that `id` matches the OpenAPI `VaultId` pattern (`^[A-Za-z0-9._-]+$`, 1..=128).
    pub fn validated(id: impl Into<String>) -> Result<Self, &'static str> {
        let id = id.into();
        if id.is_empty() || id.len() > 128 {
            return Err("vault_id must be between 1 and 128 characters");
        }
        if !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err("vault_id may only contain ASCII letters, digits, '.', '_', or '-'");
        }
        Ok(Self(id))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for VaultId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for VaultId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<String> for VaultId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for VaultId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Stable identifier for a server user account.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UserId(pub String);

impl UserId {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for UserId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for UserId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<String> for UserId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for UserId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Client-generated idempotency and self-save deduplication token.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MutationId(pub String);

impl MutationId {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for MutationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for MutationId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<String> for MutationId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for MutationId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Identifier for a reversible trash operation receipt.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TrashReceiptId(pub String);

impl TrashReceiptId {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TrashReceiptId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for TrashReceiptId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<String> for TrashReceiptId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for TrashReceiptId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Opaque compare-and-swap revision token mapping to HTTP `ETag` / `If-Match`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Revision(pub String);

impl Revision {
    #[must_use]
    pub fn new(rev: impl Into<String>) -> Self {
        Self(rev.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Formats the revision as a strong HTTP `ETag` header value (`"<rev>"`).
    #[must_use]
    pub fn to_etag(&self) -> String {
        format!("\"{}\"", self.0)
    }

    /// Parses an HTTP `ETag` or `If-Match` value (with optional `W/` prefix and quotes).
    #[must_use]
    pub fn from_etag(etag: &str) -> Self {
        let trimmed = etag.trim();
        let trimmed = trimmed.strip_prefix("W/").unwrap_or(trimmed);
        let unquoted = trimmed
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(trimmed);
        Self(unquoted.to_owned())
    }
}

impl fmt::Display for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for Revision {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<String> for Revision {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for Revision {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Validation errors for [`VaultPath`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VaultPathError {
    Empty,
    LeadingSlash,
    TrailingSlash,
    Backslash,
    ControlChar,
    EmptySegment,
    DotSegment,
    ParentTraversal,
}

impl fmt::Display for VaultPathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::Empty => "vault path must not be empty",
            Self::LeadingSlash => "vault path must not start with '/'",
            Self::TrailingSlash => "vault path must not end with '/'",
            Self::Backslash => "vault path must not contain '\\'",
            Self::ControlChar => "vault path must not contain NUL or ASCII control characters",
            Self::EmptySegment => "vault path must not contain empty path segments ('//')",
            Self::DotSegment => "vault path must not contain '.' segments",
            Self::ParentTraversal => "vault path must not contain '..' segments",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for VaultPathError {}

/// Validated, normalized UTF-8 vault-relative POSIX path.
///
/// Guarantees:
/// - No leading `/` or trailing `/` (except the explicit vault root created via [`VaultPath::root`] or [`VaultPath::new_folder`])
/// - No backslashes (`\`)
/// - No NUL (`\0`) or ASCII control characters
/// - No empty (`//`), `.`, or `..` segments
///
/// Validation is enforced both on construction and during deserialization.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VaultPath(String);

impl VaultPath {
    /// Creates a non-empty validated vault path (for files, notes, attachments, or non-root folders).
    pub fn new(raw: impl AsRef<str>) -> Result<Self, VaultPathError> {
        let s = raw.as_ref();
        if s.is_empty() {
            return Err(VaultPathError::Empty);
        }
        Self::validate_non_empty(s)?;
        Ok(Self(s.to_owned()))
    }

    /// Returns the vault root folder path (`""`).
    #[must_use]
    pub fn root() -> Self {
        Self(String::new())
    }

    /// Creates a validated folder path, allowing `""` to represent the vault root.
    pub fn new_folder(raw: impl AsRef<str>) -> Result<Self, VaultPathError> {
        let s = raw.as_ref();
        if s.is_empty() {
            return Ok(Self::root());
        }
        Self::validate_non_empty(s)?;
        Ok(Self(s.to_owned()))
    }

    fn validate_non_empty(s: &str) -> Result<(), VaultPathError> {
        if s.bytes().any(|b| b == 0 || b.is_ascii_control()) {
            return Err(VaultPathError::ControlChar);
        }
        if s.contains('\\') {
            return Err(VaultPathError::Backslash);
        }
        if s.starts_with('/') {
            return Err(VaultPathError::LeadingSlash);
        }
        if s.ends_with('/') {
            return Err(VaultPathError::TrailingSlash);
        }
        for segment in s.split('/') {
            match segment {
                "" => return Err(VaultPathError::EmptySegment),
                "." => return Err(VaultPathError::DotSegment),
                ".." => return Err(VaultPathError::ParentTraversal),
                _ => {}
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns the parent folder path, or `None` if this path is already the vault root.
    #[must_use]
    pub fn parent(&self) -> Option<Self> {
        if self.0.is_empty() {
            return None;
        }
        match self.0.rsplit_once('/') {
            Some((parent, _)) => Some(Self(parent.to_owned())),
            None => Some(Self::root()),
        }
    }

    /// Returns the final path segment, or `None` if this path is the vault root.
    #[must_use]
    pub fn file_name(&self) -> Option<&str> {
        if self.0.is_empty() {
            return None;
        }
        Some(
            self.0
                .rsplit_once('/')
                .map_or(self.0.as_str(), |(_, name)| name),
        )
    }

    /// Returns the file extension (without leading `.`), if present.
    #[must_use]
    pub fn extension(&self) -> Option<&str> {
        let name = self.file_name()?;
        let (stem, ext) = name.rsplit_once('.')?;
        if stem.is_empty() { None } else { Some(ext) }
    }

    /// Joins a validated relative sub-path onto this path.
    pub fn join(&self, relative: impl AsRef<str>) -> Result<Self, VaultPathError> {
        let rel = Self::new(relative)?;
        if self.0.is_empty() {
            Ok(rel)
        } else {
            Ok(Self(format!("{}/{}", self.0, rel.0)))
        }
    }

    #[must_use]
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl fmt::Display for VaultPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for VaultPath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for VaultPath {
    type Err = VaultPathError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl TryFrom<String> for VaultPath {
    type Error = VaultPathError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl TryFrom<&str> for VaultPath {
    type Error = VaultPathError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl Serialize for VaultPath {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for VaultPath {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::new_folder(&raw).map_err(de::Error::custom)
    }
}

/// Authentication mode enforced by the server.
///
/// Personal Access Tokens (`rstd_pat_...`) are supported inside both OAuth modes
/// (`OAuth2Embedded` and `OAuth2External`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AuthMode {
    #[default]
    #[serde(rename = "none")]
    None,
    #[serde(rename = "oauth2-embedded")]
    OAuth2Embedded,
    #[serde(rename = "oauth2-external")]
    OAuth2External,
}

impl AuthMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::OAuth2Embedded => "oauth2-embedded",
            Self::OAuth2External => "oauth2-external",
        }
    }
}

impl fmt::Display for AuthMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Server-wide RBAC role ordered from lowest to highest privilege:
/// `Viewer < Member < Admin < Owner`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerRole {
    Viewer,
    Member,
    Admin,
    Owner,
}

impl ServerRole {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Member => "member",
            Self::Admin => "admin",
            Self::Owner => "owner",
        }
    }

    #[must_use]
    pub const fn is_admin(self) -> bool {
        matches!(self, Self::Admin | Self::Owner)
    }
}

impl fmt::Display for ServerRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Per-vault ACL permission ordered from lowest to highest privilege:
/// `None < Read < Write < Admin`.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum VaultPermission {
    #[default]
    None,
    Read,
    Write,
    Admin,
}

impl VaultPermission {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Read => "read",
            Self::Write => "write",
            Self::Admin => "admin",
        }
    }

    #[must_use]
    pub const fn can_read(self) -> bool {
        matches!(self, Self::Read | Self::Write | Self::Admin)
    }

    #[must_use]
    pub const fn can_write(self) -> bool {
        matches!(self, Self::Write | Self::Admin)
    }

    #[must_use]
    pub const fn can_admin(self) -> bool {
        matches!(self, Self::Admin)
    }
}

impl fmt::Display for VaultPermission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Error returned when parsing an unrecognized OAuth 2.1 scope string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidOAuthScope(pub String);

impl fmt::Display for InvalidOAuthScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown OAuth scope '{}'", self.0)
    }
}

impl std::error::Error for InvalidOAuthScope {}

/// Canonical OAuth 2.1 scopes advertised by `rustidian-server` (12 scopes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum OAuthScope {
    #[serde(rename = "vaults:read")]
    VaultsRead,
    #[serde(rename = "vaults:write")]
    VaultsWrite,
    #[serde(rename = "notes:read")]
    NotesRead,
    #[serde(rename = "notes:write")]
    NotesWrite,
    #[serde(rename = "notes:delete")]
    NotesDelete,
    #[serde(rename = "recovery:read")]
    RecoveryRead,
    #[serde(rename = "recovery:write")]
    RecoveryWrite,
    #[serde(rename = "profile:read")]
    ProfileRead,
    #[serde(rename = "profile:write")]
    ProfileWrite,
    #[serde(rename = "admin:users")]
    AdminUsers,
    #[serde(rename = "admin:server")]
    AdminServer,
    #[serde(rename = "offline_access")]
    OfflineAccess,
}

impl OAuthScope {
    pub const ALL: &'static [Self] = &[
        Self::VaultsRead,
        Self::VaultsWrite,
        Self::NotesRead,
        Self::NotesWrite,
        Self::NotesDelete,
        Self::RecoveryRead,
        Self::RecoveryWrite,
        Self::ProfileRead,
        Self::ProfileWrite,
        Self::AdminUsers,
        Self::AdminServer,
        Self::OfflineAccess,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VaultsRead => "vaults:read",
            Self::VaultsWrite => "vaults:write",
            Self::NotesRead => "notes:read",
            Self::NotesWrite => "notes:write",
            Self::NotesDelete => "notes:delete",
            Self::RecoveryRead => "recovery:read",
            Self::RecoveryWrite => "recovery:write",
            Self::ProfileRead => "profile:read",
            Self::ProfileWrite => "profile:write",
            Self::AdminUsers => "admin:users",
            Self::AdminServer => "admin:server",
            Self::OfflineAccess => "offline_access",
        }
    }
}

impl fmt::Display for OAuthScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for OAuthScope {
    type Err = InvalidOAuthScope;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "vaults:read" => Ok(Self::VaultsRead),
            "vaults:write" => Ok(Self::VaultsWrite),
            "notes:read" => Ok(Self::NotesRead),
            "notes:write" => Ok(Self::NotesWrite),
            "notes:delete" => Ok(Self::NotesDelete),
            "recovery:read" => Ok(Self::RecoveryRead),
            "recovery:write" => Ok(Self::RecoveryWrite),
            "profile:read" => Ok(Self::ProfileRead),
            "profile:write" => Ok(Self::ProfileWrite),
            "admin:users" => Ok(Self::AdminUsers),
            "admin:server" => Ok(Self::AdminServer),
            "offline_access" => Ok(Self::OfflineAccess),
            other => Err(InvalidOAuthScope(other.to_owned())),
        }
    }
}
