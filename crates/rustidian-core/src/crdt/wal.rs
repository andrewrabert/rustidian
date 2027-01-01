//! Client offline CRDT Write-Ahead Log (`CollabWal`) per `MULTIUSER_EDITING.md` §6.2.
//!
//! Format:
//! - Magic (`b"RWAL0001"`, 8 bytes) + `header_len: u32` + `header_crc32: u32` + JSON [`WalHeader`]
//! - Zero or more length-prefixed CRC32-verified [`WalFrame`] records:
//!   `frame_len: u32` + `frame_crc32: u32` + (`client_seq: u64`, `mutation_id`, raw update bytes)
//!
//! Security & durability guarantees:
//! - Directory `0700` and file `0600` permissions on Unix; symlinks are rejected.
//! - Per-document size bound (default 16 MiB); when exceeded, pending `TextUpdate` frames
//!   are compacted in-place while preserving `base_text` for compaction-epoch fallback.
//! - Crash recovery stops cleanly at any truncated or CRC-corrupted trailing frame.

use super::{
    CrdtError, MAX_UPDATE_BYTES, StateVector, crc32_ieee,
    text::{TextCrdt, TextUpdate},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

/// Default per-document WAL size bound (16 MiB).
pub const MAX_WAL_BYTES_PER_DOC: usize = 16 * 1024 * 1024;

/// Current WAL binary format version.
pub const WAL_FORMAT_VERSION: u32 = 1;

const WAL_MAGIC: &[u8; 8] = b"RWAL0001";

/// WAL file header persisted at byte offset 0.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalHeader {
    pub format_version: u32,
    pub path: String,
    pub doc_id: String,
    pub compaction_epoch: u64,
    pub base_sha256: String,
    pub base_state_vector: Vec<u8>,
    pub base_text: String,
}

/// Single unacknowledged client update record stored in the WAL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalFrame {
    pub client_seq: u64,
    pub mutation_id: String,
    pub update_bytes: Vec<u8>,
}

/// Result of reading a WAL file from disk (including crash-recovery truncation status).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalReadReport {
    pub header: WalHeader,
    pub frames: Vec<WalFrame>,
    /// True if a partial or corrupted trailing frame was safely ignored during recovery.
    pub truncated_corrupt_tail: bool,
    /// Byte offset of the end of the last valid frame.
    pub valid_bytes: usize,
}

/// Bounded, CRC32-checked per-document offline WAL file store.
#[derive(Clone, Debug)]
pub struct CollabWal {
    file_path: PathBuf,
    header: WalHeader,
    frames: Vec<WalFrame>,
    max_bytes: usize,
    current_bytes: usize,
    truncated_corrupt_tail: bool,
}

impl CollabWal {
    /// Creates or overwrites a WAL file atomically with `0700` parent / `0600` file permissions.
    pub fn create(file_path: impl Into<PathBuf>, header: WalHeader) -> Result<Self, CrdtError> {
        Self::create_with_limit(file_path, header, MAX_WAL_BYTES_PER_DOC)
    }

    /// Creates a WAL file with an explicit maximum byte bound (useful for tests).
    pub fn create_with_limit(
        file_path: impl Into<PathBuf>,
        mut header: WalHeader,
        max_bytes: usize,
    ) -> Result<Self, CrdtError> {
        header.format_version = WAL_FORMAT_VERSION;
        let file_path = file_path.into();
        reject_symlink(&file_path)?;
        ensure_private_parent(&file_path)?;
        let encoded_header = encode_header(&header)?;
        if encoded_header.len() > max_bytes {
            return Err(CrdtError::WalLimitExceeded {
                bytes: encoded_header.len(),
                max_bytes,
            });
        }
        atomic_write_private(&file_path, &encoded_header)?;
        Ok(Self {
            file_path,
            header,
            frames: Vec::new(),
            max_bytes,
            current_bytes: encoded_header.len(),
            truncated_corrupt_tail: false,
        })
    }

    /// Opens an existing WAL file from disk, recovering all valid frames and safely
    /// stopping at any partial/corrupted trailing frame left by a crash.
    pub fn open(file_path: impl Into<PathBuf>) -> Result<Self, CrdtError> {
        Self::open_with_limit(file_path, MAX_WAL_BYTES_PER_DOC)
    }

    /// Opens an existing WAL file with an explicit byte limit.
    pub fn open_with_limit(
        file_path: impl Into<PathBuf>,
        max_bytes: usize,
    ) -> Result<Self, CrdtError> {
        let file_path = file_path.into();
        reject_symlink(&file_path)?;
        let mut raw = Vec::new();
        File::open(&file_path)
            .map_err(|e| CrdtError::Io(e.to_string()))?
            .read_to_end(&mut raw)
            .map_err(|e| CrdtError::Io(e.to_string()))?;

        let report = decode_wal_bytes(&raw)?;
        if report.truncated_corrupt_tail {
            // Cleanly truncate corrupted partial tail on disk so subsequent appends remain valid.
            let file = OpenOptions::new()
                .write(true)
                .open(&file_path)
                .map_err(|e| CrdtError::Io(e.to_string()))?;
            file.set_len(report.valid_bytes as u64)
                .map_err(|e| CrdtError::Io(e.to_string()))?;
            file.sync_all().map_err(|e| CrdtError::Io(e.to_string()))?;
        }
        Ok(Self {
            file_path,
            header: report.header,
            frames: report.frames,
            max_bytes,
            current_bytes: report.valid_bytes,
            truncated_corrupt_tail: report.truncated_corrupt_tail,
        })
    }

    #[must_use]
    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    #[must_use]
    pub fn header(&self) -> &WalHeader {
        &self.header
    }

    #[must_use]
    pub fn frames(&self) -> &[WalFrame] {
        &self.frames
    }

    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.frames.len()
    }

    #[must_use]
    pub fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    #[must_use]
    pub fn truncated_corrupt_tail(&self) -> bool {
        self.truncated_corrupt_tail
    }

    /// Appends a CRC32-checked frame to the WAL. If appending would exceed the per-doc
    /// size bound, compacts pending text updates in-place while preserving `base_text`.
    pub fn append(&mut self, frame: WalFrame) -> Result<(), CrdtError> {
        reject_symlink(&self.file_path)?;
        let encoded = encode_frame(&frame)?;
        if self.current_bytes.saturating_add(encoded.len()) > self.max_bytes {
            self.compact_in_place_with(frame)?;
            return Ok(());
        }

        let mut file = OpenOptions::new()
            .append(true)
            .open(&self.file_path)
            .map_err(|e| CrdtError::Io(e.to_string()))?;
        file.write_all(&encoded)
            .map_err(|e| CrdtError::Io(e.to_string()))?;
        file.sync_all().map_err(|e| CrdtError::Io(e.to_string()))?;
        self.current_bytes += encoded.len();
        self.frames.push(frame);
        Ok(())
    }

    /// Removes acknowledged frames (`client_seq <= acked_client_seq`). If no pending
    /// frames remain, removes the WAL file cleanly from disk.
    pub fn ack_up_to(&mut self, acked_client_seq: u64) -> Result<(), CrdtError> {
        self.frames.retain(|f| f.client_seq > acked_client_seq);
        if self.frames.is_empty() {
            self.current_bytes = 0;
            if self.file_path.exists() {
                fs::remove_file(&self.file_path).map_err(|e| CrdtError::Io(e.to_string()))?;
            }
            return Ok(());
        }
        self.rewrite_atomic()
    }

    /// Deletes the WAL file from disk.
    pub fn remove(self) -> Result<(), CrdtError> {
        if self.file_path.exists() {
            reject_symlink(&self.file_path)?;
            fs::remove_file(&self.file_path).map_err(|e| CrdtError::Io(e.to_string()))?;
        }
        Ok(())
    }

    /// Compacts all pending frames (plus `incoming`) into a single merged CRDT delta frame
    /// while preserving `header.base_text`, `header.base_sha256`, and `header.compaction_epoch`.
    fn compact_in_place_with(&mut self, incoming: WalFrame) -> Result<(), CrdtError> {
        let mut crdt =
            TextCrdt::seed_from_text(&self.header.base_text, self.header.compaction_epoch)?;
        let base_sv = if self.header.base_state_vector.is_empty() {
            crdt.state_vector()
        } else {
            TextCrdt::decode_state_vector(&self.header.base_state_vector)
                .unwrap_or_else(|_| StateVector::default())
        };

        for existing in &self.frames {
            let upd = TextCrdt::decode_update_bytes(&existing.update_bytes, MAX_UPDATE_BYTES)?;
            crdt.apply_update(&upd)?;
        }
        let inc_upd = TextCrdt::decode_update_bytes(&incoming.update_bytes, MAX_UPDATE_BYTES)?;
        crdt.apply_update(&inc_upd)?;

        let merged_update = crdt.encode_diff_since(&base_sv);
        let merged_bytes = TextCrdt::encode_update_bytes(&merged_update);
        let merged_frame = WalFrame {
            client_seq: incoming.client_seq,
            mutation_id: incoming.mutation_id,
            update_bytes: merged_bytes,
        };

        let header_bytes = encode_header(&self.header)?;
        let frame_bytes = encode_frame(&merged_frame)?;
        let total = header_bytes.len().saturating_add(frame_bytes.len());
        if total > self.max_bytes {
            return Err(CrdtError::WalLimitExceeded {
                bytes: total,
                max_bytes: self.max_bytes,
            });
        }

        let mut buf = Vec::with_capacity(total);
        buf.extend_from_slice(&header_bytes);
        buf.extend_from_slice(&frame_bytes);
        atomic_write_private(&self.file_path, &buf)?;
        self.frames = vec![merged_frame];
        self.current_bytes = total;
        Ok(())
    }

    fn rewrite_atomic(&mut self) -> Result<(), CrdtError> {
        let mut buf = encode_header(&self.header)?;
        for frame in &self.frames {
            buf.extend_from_slice(&encode_frame(frame)?);
        }
        if buf.len() > self.max_bytes {
            return Err(CrdtError::WalLimitExceeded {
                bytes: buf.len(),
                max_bytes: self.max_bytes,
            });
        }
        atomic_write_private(&self.file_path, &buf)?;
        self.current_bytes = buf.len();
        Ok(())
    }
}

/// Decodes raw WAL bytes in-memory, safely stopping at any partial or CRC-corrupt trailing frame.
pub fn decode_wal_bytes(raw: &[u8]) -> Result<WalReadReport, CrdtError> {
    if raw.len() < WAL_MAGIC.len() + 8 {
        return Err(CrdtError::MalformedFrame("truncated WAL header".into()));
    }
    if &raw[..WAL_MAGIC.len()] != WAL_MAGIC {
        return Err(CrdtError::MalformedFrame("invalid WAL magic bytes".into()));
    }
    let header_len = u32::from_le_bytes(
        raw[8..12]
            .try_into()
            .map_err(|_| CrdtError::MalformedFrame("missing WAL header len".into()))?,
    ) as usize;
    let header_crc = u32::from_le_bytes(
        raw[12..16]
            .try_into()
            .map_err(|_| CrdtError::MalformedFrame("missing WAL header crc".into()))?,
    );
    let header_end = 16usize
        .checked_add(header_len)
        .ok_or_else(|| CrdtError::MalformedFrame("WAL header length overflow".into()))?;
    if header_end > raw.len() {
        return Err(CrdtError::MalformedFrame(
            "truncated WAL header body".into(),
        ));
    }
    let header_payload = &raw[16..header_end];
    if crc32_ieee(header_payload) != header_crc {
        return Err(CrdtError::ChecksumMismatch);
    }
    let header: WalHeader = serde_json::from_slice(header_payload)
        .map_err(|e| CrdtError::MalformedFrame(e.to_string()))?;
    if header.format_version != WAL_FORMAT_VERSION {
        return Err(CrdtError::UnsupportedVersion(header.format_version));
    }

    let mut pos = header_end;
    let mut frames = Vec::new();
    let mut truncated_corrupt_tail = false;

    while pos < raw.len() {
        // Need at least 8 bytes for frame_len + frame_crc32.
        if pos + 8 > raw.len() {
            truncated_corrupt_tail = true;
            break;
        }
        let frame_len =
            u32::from_le_bytes([raw[pos], raw[pos + 1], raw[pos + 2], raw[pos + 3]]) as usize;
        let frame_crc =
            u32::from_le_bytes([raw[pos + 4], raw[pos + 5], raw[pos + 6], raw[pos + 7]]);
        let Some(frame_end) = pos.checked_add(8).and_then(|p| p.checked_add(frame_len)) else {
            truncated_corrupt_tail = true;
            break;
        };
        if frame_end > raw.len() {
            truncated_corrupt_tail = true;
            break;
        }
        let payload = &raw[pos + 8..frame_end];
        if crc32_ieee(payload) != frame_crc {
            truncated_corrupt_tail = true;
            break;
        }
        match decode_frame_payload(payload) {
            Ok(frame) => {
                frames.push(frame);
                pos = frame_end;
            }
            Err(_) => {
                truncated_corrupt_tail = true;
                break;
            }
        }
    }

    Ok(WalReadReport {
        header,
        frames,
        truncated_corrupt_tail,
        valid_bytes: pos,
    })
}

fn encode_header(header: &WalHeader) -> Result<Vec<u8>, CrdtError> {
    let payload =
        serde_json::to_vec(header).map_err(|e| CrdtError::MalformedFrame(e.to_string()))?;
    let len = u32::try_from(payload.len())
        .map_err(|_| CrdtError::MalformedFrame("WAL header too large".into()))?;
    let crc = crc32_ieee(&payload);
    let mut out = Vec::with_capacity(16 + payload.len());
    out.extend_from_slice(WAL_MAGIC);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

fn encode_frame(frame: &WalFrame) -> Result<Vec<u8>, CrdtError> {
    let mut_bytes = frame.mutation_id.as_bytes();
    let mut_len = u32::try_from(mut_bytes.len())
        .map_err(|_| CrdtError::MalformedFrame("mutation_id too large".into()))?;
    let upd_len = u32::try_from(frame.update_bytes.len())
        .map_err(|_| CrdtError::MalformedFrame("update_bytes too large".into()))?;

    let mut payload = Vec::with_capacity(8 + 4 + mut_bytes.len() + 4 + frame.update_bytes.len());
    payload.extend_from_slice(&frame.client_seq.to_le_bytes());
    payload.extend_from_slice(&mut_len.to_le_bytes());
    payload.extend_from_slice(mut_bytes);
    payload.extend_from_slice(&upd_len.to_le_bytes());
    payload.extend_from_slice(&frame.update_bytes);

    let frame_len = u32::try_from(payload.len())
        .map_err(|_| CrdtError::MalformedFrame("WAL frame too large".into()))?;
    let frame_crc = crc32_ieee(&payload);
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&frame_len.to_le_bytes());
    out.extend_from_slice(&frame_crc.to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

fn decode_frame_payload(payload: &[u8]) -> Result<WalFrame, CrdtError> {
    if payload.len() < 16 {
        return Err(CrdtError::MalformedFrame("truncated WAL frame".into()));
    }
    let client_seq = u64::from_le_bytes(
        payload[0..8]
            .try_into()
            .map_err(|_| CrdtError::MalformedFrame("bad client_seq".into()))?,
    );
    let mut_len = u32::from_le_bytes(
        payload[8..12]
            .try_into()
            .map_err(|_| CrdtError::MalformedFrame("bad mut_len".into()))?,
    ) as usize;
    let mut_end = 12usize
        .checked_add(mut_len)
        .ok_or_else(|| CrdtError::MalformedFrame("mut_len overflow".into()))?;
    if mut_end + 4 > payload.len() {
        return Err(CrdtError::MalformedFrame("truncated mutation_id".into()));
    }
    let mutation_id = std::str::from_utf8(&payload[12..mut_end])
        .map_err(|_| CrdtError::InvalidUtf8)?
        .to_owned();
    let upd_len = u32::from_le_bytes(
        payload[mut_end..mut_end + 4]
            .try_into()
            .map_err(|_| CrdtError::MalformedFrame("bad upd_len".into()))?,
    ) as usize;
    let upd_start = mut_end + 4;
    let upd_end = upd_start
        .checked_add(upd_len)
        .ok_or_else(|| CrdtError::MalformedFrame("upd_len overflow".into()))?;
    if upd_end != payload.len() {
        return Err(CrdtError::MalformedFrame(
            "WAL frame payload length mismatch".into(),
        ));
    }
    let update_bytes = payload[upd_start..upd_end].to_vec();
    // Validate TextUpdate framing if non-empty? Keep raw bytes so WAL supports both text & excalidraw.
    let _ = TextUpdate::default;
    Ok(WalFrame {
        client_seq,
        mutation_id,
        update_bytes,
    })
}

fn reject_symlink(path: &Path) -> Result<(), CrdtError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(CrdtError::Io("refusing to open symlinked WAL path".into()))
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(CrdtError::Io(e.to_string())),
    }
}

fn ensure_private_parent(file_path: &Path) -> Result<(), CrdtError> {
    let Some(parent) = file_path.parent() else {
        return Err(CrdtError::Io("WAL path has no parent directory".into()));
    };
    if parent.as_os_str().is_empty() {
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(parent)
        .map_err(|e| CrdtError::Io(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
            .map_err(|e| CrdtError::Io(e.to_string()))?;
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
fn atomic_write_private(_file_path: &Path, _data: &[u8]) -> Result<(), CrdtError> {
    Err(CrdtError::Io(
        "Local WAL persistence is not supported in the browser.".into(),
    ))
}

#[cfg(not(target_arch = "wasm32"))]
fn atomic_write_private(file_path: &Path, data: &[u8]) -> Result<(), CrdtError> {
    let parent = file_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut tmp =
        tempfile::NamedTempFile::new_in(parent).map_err(|e| CrdtError::Io(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| CrdtError::Io(e.to_string()))?;
    }
    tmp.write_all(data)
        .map_err(|e| CrdtError::Io(e.to_string()))?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| CrdtError::Io(e.to_string()))?;
    tmp.persist(file_path)
        .map_err(|e| CrdtError::Io(e.error.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(file_path, fs::Permissions::from_mode(0o600))
            .map_err(|e| CrdtError::Io(e.to_string()))?;
    }
    Ok(())
}
