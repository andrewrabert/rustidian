//! Vault, note, folder, trash, attachment, search, dataview, graph, note-aid,
//! recovery, vault-state, profile, and URI wire DTOs matching `openapi.yaml`.

use crate::ids::{MutationId, Revision, TrashReceiptId, VaultId, VaultPath, VaultPermission};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn default_true() -> bool {
    true
}

fn default_depth() -> u8 {
    1
}

// ============================================================================
// Vaults & Sync
// ============================================================================

/// Pre-populated file timestamps carried in `VaultSnapshot` and event payloads
/// so graph chronology and metadata views require zero filesystem calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeTimestamps {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_ms: Option<i64>,
    #[serde(default)]
    pub size_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultSummary {
    pub id: VaultId,
    pub name: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub loose: bool,
    pub permission: VaultPermission,
    pub note_count: u64,
    pub attachment_count: u64,
    pub folder_count: u64,
    pub revision: u64,
    #[serde(default)]
    pub content_indexed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultDetailDto {
    #[serde(flatten)]
    pub summary: VaultSummary,
    pub etag: String,
    pub default_permission: VaultPermission,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_time_ms: Option<u64>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateVaultRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<VaultId>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subdir: Option<String>,
    #[serde(default = "default_true")]
    pub create_if_missing: bool,
    #[serde(default)]
    pub default_permission: VaultPermission,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateVaultRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_permission: Option<VaultPermission>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultStatusDto {
    pub vault_id: VaultId,
    pub revision: u64,
    pub content_indexed: bool,
    pub indexing: bool,
    pub processed: u64,
    pub total: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_time_ms: Option<u64>,
    #[serde(default)]
    pub busy_notes: Vec<VaultPath>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VaultConfigDto {
    pub vault_id: VaultId,
    pub revision: Revision,
    pub attachment_folder_path: String,
    #[serde(default)]
    pub obsidian_defaults: BTreeMap<String, serde_json::Value>,
    pub settings: VaultSettingsDto,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeFileItemDto {
    pub path: VaultPath,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<Revision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultTreeDto {
    pub vault_id: VaultId,
    pub loose: bool,
    pub revision: u64,
    pub notes: Vec<TreeFileItemDto>,
    pub attachments: Vec<TreeFileItemDto>,
    pub folders: Vec<VaultPath>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

// ============================================================================
// Notes & Metadata
// ============================================================================

/// Conflict handling policy for note writes and conflict resolution.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictResolution {
    #[default]
    Fail,
    Copy,
    Overwrite,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteSummary {
    pub path: VaultPath,
    pub title: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub revision: Revision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub bytes: u64,
    pub modified_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub paged: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteDocumentDto {
    pub path: VaultPath,
    pub title: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub revision: Revision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub bytes: u64,
    pub modified_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub paged: bool,
    pub content: String,
    pub total_bytes: u64,
    #[serde(default)]
    pub offset: u64,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveNoteRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<VaultPath>,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<Revision>,
    #[serde(default)]
    pub on_conflict: ConflictResolution,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutation_id: Option<MutationId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveNoteResult {
    pub path: VaultPath,
    pub revision: Revision,
    pub sha256: String,
    pub bytes: u64,
    pub modified_at: DateTime<Utc>,
    pub created: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict_copy_of: Option<VaultPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_version_id: Option<u64>,
}

/// UTF-8 byte-range surgical replacement against `base_revision`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteRangeEdit {
    pub start_byte: usize,
    pub end_byte: usize,
    pub replacement: String,
}

/// Concurrent surgical note patch (`PATCH /v1/vaults/{vault_id}/notes/{path}`).
///
/// Callers provide either `edits` or `three_way_text` (mutually exclusive).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotePatchRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<VaultPath>,
    pub base_revision: Revision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edits: Option<Vec<ByteRangeEdit>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub three_way_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutation_id: Option<MutationId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_id: Option<String>,
    #[serde(default)]
    pub strict: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotePatchResponse {
    pub path: VaultPath,
    pub revision: Revision,
    pub sha256: String,
    pub bytes: u64,
    pub modified_at: DateTime<Utc>,
    pub merged_into_collab: bool,
    pub applied_edits: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateNoteRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<VaultPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<VaultPath>,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub on_conflict: ConflictResolution,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveConflictRequest {
    pub path: VaultPath,
    pub content: String,
    pub resolution: ConflictResolution,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutation_id: Option<MutationId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportHtmlRequest {
    pub html: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<VaultPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadingDto {
    pub level: u8,
    pub title: String,
    pub character: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteOutlineDto {
    pub path: VaultPath,
    pub revision: Revision,
    pub headings: Vec<HeadingDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockDto {
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchedFragmentKind {
    Heading,
    Block,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchedFragmentDto {
    pub fragment: String,
    pub kind: MatchedFragmentKind,
    pub start: usize,
    pub end: usize,
    pub line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteBlocksDto {
    pub path: VaultPath,
    pub revision: Revision,
    pub blocks: Vec<BlockDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_fragment: Option<MatchedFragmentDto>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    Wikilink,
    Markdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedTargetKind {
    Note,
    Attachment,
    Unresolved,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingLinkDto {
    pub raw: String,
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fragment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    pub kind: LinkKind,
    pub embed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_path: Option<VaultPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_kind: Option<ResolvedTargetKind>,
    pub start: usize,
    pub end: usize,
    pub line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteLinksDto {
    pub path: VaultPath,
    pub revision: Revision,
    pub links: Vec<OutgoingLinkDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedMentionDto {
    pub path: VaultPath,
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub before: String,
    pub link: String,
    pub after: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklinksDto {
    pub path: VaultPath,
    pub backlinks: Vec<LinkedMentionDto>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteRangeDto {
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NotePropertiesDto {
    pub path: VaultPath,
    pub revision: Revision,
    pub has_frontmatter: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontmatter_range: Option<ByteRangeDto>,
    pub properties: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PropertyPatchRequest {
    pub value: serde_json::Value,
}

// ============================================================================
// Folders, Entries & Trash
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateFolderRequest {
    pub path: VaultPath,
    #[serde(default = "default_true")]
    pub parents: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderEntryDto {
    pub path: VaultPath,
    pub created: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyEntryRequest {
    pub from: VaultPath,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_parent: Option<VaultPath>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyEntryResponse {
    pub from: VaultPath,
    pub to: VaultPath,
    pub copied_files: u64,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateLinksMode {
    #[default]
    Auto,
    Yes,
    No,
    PlanOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameRewriteDto {
    pub note_path: VaultPath,
    pub occurrences: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenamePlanDto {
    pub planned: bool,
    pub from: VaultPath,
    pub to: VaultPath,
    pub affected_entries: Vec<VaultPath>,
    pub rewrites: Vec<RenameRewriteDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameEntryRequest {
    pub from: VaultPath,
    pub to: VaultPath,
    #[serde(default)]
    pub update_links: UpdateLinksMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<Revision>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameOutcomeDto {
    pub planned: bool,
    pub path: VaultPath,
    pub updated_notes: u32,
    #[serde(default)]
    pub updated_note_paths: Vec<VaultPath>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveEntriesRequest {
    pub paths: Vec<VaultPath>,
    pub target_folder: VaultPath,
    #[serde(default)]
    pub create_folder: bool,
    #[serde(default)]
    pub update_links: UpdateLinksMode,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovedEntryDto {
    pub from: VaultPath,
    pub to: VaultPath,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveEntriesResult {
    pub planned: bool,
    pub moved: Vec<MovedEntryDto>,
    pub updated_notes: u32,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashEntriesRequest {
    pub paths: Vec<VaultPath>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub expected_revisions: BTreeMap<VaultPath, Revision>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Note,
    Attachment,
    Folder,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashEntryDto {
    pub original_path: VaultPath,
    pub kind: EntryKind,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashReceipt {
    pub trash_id: TrashReceiptId,
    pub trashed_at: DateTime<Utc>,
    pub entries: Vec<TrashEntryDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashRestoreRequest {
    pub trash_id: TrashReceiptId,
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoredPathDto {
    pub original_path: VaultPath,
    pub restored_path: VaultPath,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashRestoreResult {
    pub trash_id: TrashReceiptId,
    pub restored_paths: Vec<RestoredPathDto>,
}

// ============================================================================
// Attachments & Drawings
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentSummary {
    pub path: VaultPath,
    pub content_type: String,
    pub bytes: u64,
    pub revision: Revision,
    pub sha256: String,
    pub modified_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportAttachmentRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<VaultPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<VaultPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    pub bytes: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_note: Option<VaultPath>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateDrawingRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<VaultPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<DateTime<Utc>>,
}

// ============================================================================
// Search, Query, Dataview & Knowledge Graph
// ============================================================================

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileMatchDto {
    pub path: VaultPath,
    pub kind: EntryKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_alias: Option<String>,
    pub score: f64,
    #[serde(default)]
    pub indices: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileSearchResponseDto {
    pub query: String,
    pub vault_revision: u64,
    pub matches: Vec<FileMatchDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryRequest {
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchPreviewDto {
    pub before: String,
    pub matched: String,
    pub after: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchQueryMatchDto {
    pub path: VaultPath,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<SearchPreviewDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryResultDto {
    pub query: String,
    pub vault_revision: u64,
    pub total_matches: u64,
    pub matches: Vec<SearchQueryMatchDto>,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataviewRequest {
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<VaultPath>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataviewCellDto {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataviewTableDto {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<DataviewCellDto>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataviewStatus {
    Table,
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataviewOutcomeDto {
    pub status: DataviewStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<DataviewTableDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveLinkRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<VaultPath>,
    pub target: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveLinkResponse {
    pub resolved: bool,
    pub kind: ResolvedTargetKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<VaultPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fragment: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphNodeKind {
    Note,
    Unresolved,
    Attachment,
    Tag,
    Author,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphFocusDto {
    #[serde(default)]
    pub author: Vec<String>,
    #[serde(default)]
    pub note_type: Vec<String>,
    #[serde(default)]
    pub folder: Vec<String>,
    #[serde(default)]
    pub show_authors: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphGroupDto {
    pub query: String,
    pub color: [u8; 4],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphOptionsDto {
    #[serde(default)]
    pub filter: String,
    #[serde(default)]
    pub focus: GraphFocusDto,
    #[serde(default)]
    pub groups: Vec<GraphGroupDto>,
    #[serde(default)]
    pub tags: bool,
    #[serde(default)]
    pub attachments: bool,
    #[serde(default)]
    pub existing_only: bool,
    #[serde(default = "default_true")]
    pub orphans: bool,
}

impl Default for GraphOptionsDto {
    fn default() -> Self {
        Self {
            filter: String::new(),
            focus: GraphFocusDto::default(),
            groups: Vec::new(),
            tags: false,
            attachments: false,
            existing_only: false,
            orphans: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalGraphRequestDto {
    #[serde(flatten)]
    pub options: GraphOptionsDto,
    pub root: VaultPath,
    #[serde(default = "default_depth")]
    pub depth: u8,
    #[serde(default = "default_true")]
    pub incoming: bool,
    #[serde(default = "default_true")]
    pub outgoing: bool,
    #[serde(default)]
    pub neighbor_links: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphNodeDto {
    pub index: usize,
    pub path: String,
    pub label: String,
    pub kind: GraphNodeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphEdgeDto {
    pub from: usize,
    pub to: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphDto {
    pub vault_revision: u64,
    pub nodes: Vec<GraphNodeDto>,
    pub edges: Vec<GraphEdgeDto>,
    #[serde(default)]
    pub groups: BTreeMap<String, usize>,
    #[serde(default)]
    pub orphans: Vec<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphFacetsDto {
    pub authors: BTreeMap<String, String>,
    pub types: BTreeMap<String, String>,
    pub folders: Vec<String>,
}

// ============================================================================
// Note Aids
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateSummaryDto {
    pub path: VaultPath,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateRenderRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_path: Option<VaultPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateRenderResponse {
    pub rendered: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyNoteRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<DateTime<Utc>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeriodicGranularity {
    Weekly,
    Monthly,
    Quarterly,
    Yearly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeriodicNoteRequest {
    pub granularity: PeriodicGranularity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteAidDocumentDto {
    pub created: bool,
    pub note: NoteDocumentDto,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UniqueNoteMode {
    #[default]
    Create,
    Wikilink,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UniqueNoteRequest {
    #[serde(default)]
    pub mode: UniqueNoteMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UniqueNoteResponse {
    pub mode: UniqueNoteMode,
    pub path: VaultPath,
    pub wikilink: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<NoteDocumentDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RandomNoteResponse {
    #[serde(default)]
    pub path: Option<VaultPath>,
}

// ============================================================================
// File Recovery
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryFileDto {
    pub path: VaultPath,
    pub version_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version_id: Option<u64>,
    pub latest_timestamp_ms: i64,
    pub total_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryVersionDto {
    pub id: u64,
    pub timestamp_ms: i64,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryVersionContentDto {
    pub id: u64,
    pub timestamp_ms: i64,
    pub bytes: u64,
    pub path: VaultPath,
    pub content: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffChangeKind {
    Context,
    Removed,
    Added,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLineDto {
    pub change: DiffChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_line: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_line: Option<usize>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryDiffDto {
    pub path: VaultPath,
    pub from_version_id: u64,
    pub against: String,
    pub lines: Vec<DiffLineDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryRestoreRequest {
    pub path: VaultPath,
    pub version_id: u64,
    #[serde(default)]
    pub on_conflict: ConflictResolution,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecoveryConfigDto {
    pub interval_minutes: f64,
    pub keep_days: f64,
}

impl Default for RecoveryConfigDto {
    fn default() -> Self {
        Self {
            interval_minutes: 5.0,
            keep_days: 7.0,
        }
    }
}

// ============================================================================
// Vault State & Settings
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookmarkItemDto {
    pub path: VaultPath,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookmarksDto {
    pub revision: Revision,
    pub items: Vec<BookmarkItemDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplorerOrderDto {
    pub revision: Revision,
    pub order: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabViewMode {
    Source,
    LivePreview,
    Reading,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedTabDto {
    pub path: VaultPath,
    pub view: TabViewMode,
    pub editing_view: TabViewMode,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceLayoutDto {
    pub tabs: Vec<SavedTabDto>,
    pub active: usize,
    pub left: bool,
    pub right: bool,
    pub left_width: f32,
    pub right_width: f32,
    pub right_tab: u8,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceEntryDto {
    pub name: String,
    pub revision: Revision,
    pub modified_ms: i64,
    pub layout: WorkspaceLayoutDto,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceListDto {
    #[serde(default)]
    pub active_name: Option<String>,
    pub workspaces: Vec<WorkspaceEntryDto>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TableLayoutsDto {
    pub revision: Revision,
    pub layouts: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplatesConfigDto {
    pub folder: String,
    pub date_format: String,
    pub time_format: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyConfigDto {
    pub folder: String,
    pub format: String,
    pub template: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UniqueConfigDto {
    pub folder: String,
    pub format: String,
    pub template: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeriodicNoteConfigDto {
    pub enabled: bool,
    pub format: String,
    pub folder: String,
    pub template: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeriodicConfigDto {
    pub weekly: PeriodicNoteConfigDto,
    pub monthly: PeriodicNoteConfigDto,
    pub quarterly: PeriodicNoteConfigDto,
    pub yearly: PeriodicNoteConfigDto,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteAidsConfigDto {
    pub templates: TemplatesConfigDto,
    pub daily: DailyConfigDto,
    pub unique: UniqueConfigDto,
    pub periodic: PeriodicConfigDto,
}

/// Per-vault collaborative editing, presence, and Excalidraw CRDT settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultCollabSettings {
    pub enabled: bool,
    pub max_editors_per_note: u32,
    pub flush_debounce_ms: u32,
    pub show_agent_presence: bool,
    pub excalidraw_crdt: bool,
}

impl Default for VaultCollabSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_editors_per_note: 32,
            flush_debounce_ms: 1_500,
            show_agent_presence: true,
            excalidraw_crdt: true,
        }
    }
}

/// Partial update payload for [`VaultCollabSettings`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultCollabSettingsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_editors_per_note: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flush_debounce_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_agent_presence: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excalidraw_crdt: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VaultSettingsDto {
    pub revision: Revision,
    pub always_update_links: bool,
    pub note_aids: NoteAidsConfigDto,
    pub recovery_config: RecoveryConfigDto,
    pub attachment_folder: String,
    pub collab: VaultCollabSettings,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct VaultSettingsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub always_update_links: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_aids: Option<NoteAidsConfigDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_config: Option<RecoveryConfigDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_folder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collab: Option<VaultCollabSettingsPatch>,
}

// ============================================================================
// Synced User Profile
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppearanceMode {
    System,
    Light,
    Dark,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FontPreferencesDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monospace: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorPreferencesDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_view: Option<TabViewMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readable_line_length: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_numbers: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_size: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spellcheck: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProfilePreferencesPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub palette: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appearance: Option<AppearanceMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub button_outlines: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fonts: Option<FontPreferencesDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub math_percent: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autosave: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autosave_delay_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_trash: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<EditorPreferencesDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ribbon_shortcuts: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_layout: Option<BTreeMap<String, serde_json::Value>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProfilePreferencesDto {
    pub revision: Revision,
    pub preferences: ProfilePreferencesPatch,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeNoteTargetDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_id: Option<VaultId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<VaultPath>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeNoteDto {
    pub revision: Revision,
    #[serde(default)]
    pub target: Option<HomeNoteTargetDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeCssDto {
    pub revision: Revision,
    pub css: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeysDto {
    pub revision: Revision,
    pub bindings: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrecencyEntryDto {
    pub vault_id: VaultId,
    pub path: VaultPath,
    pub count: u64,
    pub last_opened_epoch: i64,
    pub score: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrecencyDto {
    pub entries: Vec<FrecencyEntryDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrecencyOpenItem {
    pub vault_id: VaultId,
    pub path: VaultPath,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_at_epoch: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrecencyRecordRequest {
    pub opens: Vec<FrecencyOpenItem>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DrawingLibraryDto {
    pub revision: Revision,
    #[serde(rename = "type")]
    pub library_type: String,
    pub version: u32,
    pub library_items: Vec<serde_json::Value>,
}

// ============================================================================
// URI Resolution
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppUriScheme {
    Obsidian,
    Rustidian,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveUriRequest {
    pub uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_vault_id: Option<VaultId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedAppUri {
    pub scheme: AppUriScheme,
    pub action: String,
    pub vault_id: VaultId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<VaultPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fragment: Option<String>,
}
