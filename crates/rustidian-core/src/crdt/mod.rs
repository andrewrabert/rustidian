//! Deterministic, panic-safe collaborative CRDT engine (`rustidian.collab.v1`).
//!
//! Implements:
//! - [`text::TextCrdt`]: Deterministic, non-interleaving Fugue UTF-8 sequence CRDT with
//!   strict Unicode scalar boundaries, [`RelativeAnchor`] coordinate mapping, `imara-diff`
//!   external-FS ingestion, HTTP/MCP patch alignment, and tombstone compaction.
//! - [`excalidraw::ExcalidrawCrdt`]: Hybrid element-level LWW-Map CRDT for `.excalidraw`
//!   and `.excalidraw.md` scenes with viewport-key exclusion and surrounding Markdown CRDT.
//! - [`undo::CollabUndoManager`]: Per-user origin-scoped undo/redo preserving Rustidian's
//!   500 ms / 1000 ms grouping and chronological interleaving with external markers.
//! - [`wal::CollabWal`]: Bounded, CRC32-verified, crash-recoverable client offline WAL.

pub mod excalidraw;
pub mod text;
pub mod undo;
pub mod wal;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fmt;

pub use excalidraw::{
    EXCLUDED_VIEWPORT_KEYS, ElementEntry, ExcalidrawCrdt, ExcalidrawStateVector, ExcalidrawUpdate,
};
pub use text::{
    DeleteOp, InsertOp, Side, TextCrdt, TextUpdate, diff_to_byte_edits, rebase_offline_edits,
};
pub use undo::{CAPTURE_TIMEOUT_MS, CollabUndoManager, LocalEditKind, MAX_GROUP_MS};
pub use wal::{CollabWal, MAX_WAL_BYTES_PER_DOC, WalFrame, WalHeader, WalReadReport};

/// Canonical magic header prefix for versioned `rustidian.collab.v1` binary frames.
pub const COLLAB_WIRE_MAGIC: &[u8; 20] = b"rustidian.collab.v1\0";

/// Binary wire framing format version.
pub const COLLAB_FRAME_VERSION: u8 = 1;

/// Maximum permitted size in bytes for a single encoded CRDT update frame (1 MiB).
pub const MAX_UPDATE_BYTES: usize = 1_048_576;

/// Maximum permitted operations in a single decoded CRDT update frame.
pub const MAX_OPS_PER_UPDATE: usize = 65_536;

/// Reserved actor ID for server-synthesized cold-seeding and external-FS ingestion.
pub const EXTERNAL_ACTOR_ID: u64 = 0;

/// Globally unique identifier `(actor_id, clock)` for an atomic CRDT scalar item.
pub type ItemId = (u64, u64);

/// Causal frontier mapping each `actor_id` to its next contiguous unseen clock.
pub type StateVector = BTreeMap<u64, u64>;

pub(crate) const FRAME_KIND_TEXT_UPDATE: u8 = 1;
pub(crate) const FRAME_KIND_TEXT_SV: u8 = 2;
pub(crate) const FRAME_KIND_EXCALIDRAW_UPDATE: u8 = 3;
pub(crate) const FRAME_KIND_EXCALIDRAW_SV: u8 = 4;

const FRAME_HEADER_LEN: usize = COLLAB_WIRE_MAGIC.len() + 1 + 1 + 4 + 4;

/// Result of applying a remote or local CRDT update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApplyResult {
    /// Whether the visible document content changed.
    pub changed: bool,
    /// Number of operations integrated immediately.
    pub applied_ops: usize,
    /// Number of operations still buffered waiting on causal dependencies.
    pub buffered_ops: usize,
}

/// Errors returned by the collaborative CRDT engine and WAL codec.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CrdtError {
    InvalidUtf8,
    NulByteRejected,
    OutOfBounds {
        start: usize,
        end: usize,
        len: usize,
    },
    InvalidCharBoundary {
        offset: usize,
    },
    OverlappingEdits,
    UpdateTooLarge {
        bytes: usize,
        max_bytes: usize,
    },
    TooManyOps {
        count: usize,
        max_ops: usize,
    },
    BufferLimitExceeded {
        count: usize,
        max_ops: usize,
    },
    MalformedFrame(String),
    ChecksumMismatch,
    UnsupportedVersion(u32),
    ExcalidrawParse(String),
    WalLimitExceeded {
        bytes: usize,
        max_bytes: usize,
    },
    Io(String),
}

impl fmt::Display for CrdtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 bytes in CRDT payload"),
            Self::NulByteRejected => write!(f, "NUL byte (\\0) is not allowed in CRDT text"),
            Self::OutOfBounds { start, end, len } => {
                write!(
                    f,
                    "byte range {start}..{end} out of bounds for length {len}"
                )
            }
            Self::InvalidCharBoundary { offset } => {
                write!(f, "byte offset {offset} is not a UTF-8 character boundary")
            }
            Self::OverlappingEdits => write!(f, "patch edits must be non-overlapping"),
            Self::UpdateTooLarge { bytes, max_bytes } => {
                write!(f, "CRDT update size {bytes} exceeds limit {max_bytes}")
            }
            Self::TooManyOps { count, max_ops } => {
                write!(
                    f,
                    "CRDT update operation count {count} exceeds limit {max_ops}"
                )
            }
            Self::BufferLimitExceeded { count, max_ops } => {
                write!(
                    f,
                    "out-of-order CRDT pending buffer count {count} exceeds limit {max_ops}"
                )
            }
            Self::MalformedFrame(msg) => write!(f, "malformed CRDT frame: {msg}"),
            Self::ChecksumMismatch => write!(f, "CRDT frame CRC32 checksum mismatch"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported CRDT format version {v}"),
            Self::ExcalidrawParse(msg) => write!(f, "invalid Excalidraw document: {msg}"),
            Self::WalLimitExceeded { bytes, max_bytes } => {
                write!(f, "WAL size {bytes} exceeds per-document limit {max_bytes}")
            }
            Self::Io(msg) => write!(f, "WAL I/O error: {msg}"),
        }
    }
}

impl std::error::Error for CrdtError {}

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut j = 0;
        while j < 8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            j += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// IEEE 802.3 CRC32 checksum used by wire frames and offline WAL records.
#[must_use]
pub(crate) fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

pub(crate) fn wrap_frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(FRAME_HEADER_LEN + payload.len());
    out.extend_from_slice(COLLAB_WIRE_MAGIC);
    out.push(kind);
    out.push(COLLAB_FRAME_VERSION);
    let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&crc32_ieee(payload).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

pub(crate) fn unwrap_frame(
    bytes: &[u8],
    expected_kind: u8,
    max_bytes: usize,
) -> Result<&[u8], CrdtError> {
    if bytes.len() > max_bytes {
        return Err(CrdtError::UpdateTooLarge {
            bytes: bytes.len(),
            max_bytes,
        });
    }
    if bytes.len() < FRAME_HEADER_LEN {
        return Err(CrdtError::MalformedFrame("truncated frame header".into()));
    }
    if &bytes[..COLLAB_WIRE_MAGIC.len()] != COLLAB_WIRE_MAGIC {
        return Err(CrdtError::MalformedFrame(
            "invalid wire magic header".into(),
        ));
    }
    let kind = bytes[COLLAB_WIRE_MAGIC.len()];
    if kind != expected_kind {
        return Err(CrdtError::MalformedFrame(format!(
            "unexpected frame kind {kind}, expected {expected_kind}"
        )));
    }
    let version = bytes[COLLAB_WIRE_MAGIC.len() + 1];
    if version != COLLAB_FRAME_VERSION {
        return Err(CrdtError::UnsupportedVersion(u32::from(version)));
    }
    let len_offset = COLLAB_WIRE_MAGIC.len() + 2;
    let payload_len = u32::from_le_bytes(
        bytes[len_offset..len_offset + 4]
            .try_into()
            .map_err(|_| CrdtError::MalformedFrame("missing payload length".into()))?,
    ) as usize;
    let crc_offset = len_offset + 4;
    let expected_crc = u32::from_le_bytes(
        bytes[crc_offset..crc_offset + 4]
            .try_into()
            .map_err(|_| CrdtError::MalformedFrame("missing checksum".into()))?,
    );
    let payload = &bytes[FRAME_HEADER_LEN..];
    if payload.len() != payload_len {
        return Err(CrdtError::MalformedFrame(format!(
            "payload length mismatch: header {payload_len}, actual {}",
            payload.len()
        )));
    }
    if crc32_ieee(payload) != expected_crc {
        return Err(CrdtError::ChecksumMismatch);
    }
    Ok(payload)
}

pub(crate) fn validate_no_nul(text: &str) -> Result<(), CrdtError> {
    if text.as_bytes().contains(&0) {
        return Err(CrdtError::NulByteRejected);
    }
    Ok(())
}
