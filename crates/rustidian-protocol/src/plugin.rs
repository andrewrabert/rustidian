//! Plugin IPC protocol v4 constants and host-mediated asset/export/library RPC DTOs.

use crate::collab::{AdvisoryLock, DrawingPointer};
use crate::ids::{UserId, VaultPath};
use serde::{Deserialize, Serialize};

/// Protocol version 4 replaces raw vault filesystem paths with `VaultId` + host RPCs.
pub const PLUGIN_PROTOCOL_VERSION: u32 = 4;

/// Vault capabilities forwarded to native plugins (Drawboard, Sidebar SDK) per frame.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginVaultCapabilities {
    pub can_write: bool,
    #[serde(default)]
    pub excalidraw_crdt: bool,
    #[serde(default)]
    pub advisory_locks: bool,
    /// Optional local OS directory hint for native file pickers (local vaults only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_picker_dir: Option<String>,
}

/// File type filter for host-mediated OS file pickers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginFileFilter {
    pub name: String,
    pub extensions: Vec<String>,
}

/// Result payload returned by the host after reading a locally picked file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickedFileBytes {
    pub file_name: String,
    pub bytes: Vec<u8>,
}

/// Remote collaborator pointer projected into a collaborative drawing canvas.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RemoteDrawingPointer {
    pub session_id: String,
    pub user_id: UserId,
    pub display_name: String,
    pub color_slot: u8,
    pub pointer: DrawingPointer,
}

/// Async requests emitted by a plugin inside `Painted.host_requests`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PluginHostRequest {
    ReadVaultAsset {
        request_id: u64,
        path: VaultPath,
    },
    ExportToVault {
        request_id: u64,
        suggested_folder: VaultPath,
        stem: String,
        extension: String,
        bytes: Vec<u8>,
    },
    LoadDrawingLibrary {
        request_id: u64,
    },
    SaveDrawingLibrary {
        request_id: u64,
        json: String,
    },
    PickLocalFile {
        request_id: u64,
        title: String,
        filters: Vec<PluginFileFilter>,
    },
    UpdateDrawingPointer {
        pointer: Option<DrawingPointer>,
    },
    AcquireAdvisoryLock {
        request_id: u64,
        path: VaultPath,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    ReleaseAdvisoryLock {
        request_id: u64,
        path: VaultPath,
        lock_id: String,
    },
}

/// Async responses delivered by the host inside `Frame.host_responses`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PluginHostResponse {
    AssetBytes {
        request_id: u64,
        result: Result<Vec<u8>, String>,
    },
    Exported {
        request_id: u64,
        result: Result<VaultPath, String>,
    },
    DrawingLibraryLoaded {
        request_id: u64,
        result: Result<Option<String>, String>,
    },
    DrawingLibrarySaved {
        request_id: u64,
        result: Result<(), String>,
    },
    LocalFilePicked {
        request_id: u64,
        result: Result<Option<PickedFileBytes>, String>,
    },
    RemoteDrawingPointers {
        pointers: Vec<RemoteDrawingPointer>,
    },
    AdvisoryLockAcquired {
        request_id: u64,
        result: Result<AdvisoryLock, String>,
    },
    AdvisoryLockReleased {
        request_id: u64,
        result: Result<(), String>,
    },
}
