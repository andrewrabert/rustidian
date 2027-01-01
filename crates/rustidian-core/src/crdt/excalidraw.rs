//! Hybrid Element-Level LWW-Map CRDT for Excalidraw drawings (`.excalidraw` / `.excalidraw.md`).
//!
//! - `elements`: LWW-Map keyed by element `id`, resolving concurrent updates deterministically
//!   by `max_by(version, version_nonce, actor_id)` and tombstoning via Excalidraw's native
//!   `isDeleted: true` with incremented `version`.
//! - `element_order`: Deterministic z-order derived from LWW rank keys per element ID.
//! - `app_state_shared`: LWW-Map for shared scene properties, strictly excluding per-user
//!   viewport keys (`scrollX`, `scrollY`, `zoom`, `selectedElementIds`, `activeTool`).
//! - `files`: Add-only map CRDT keyed by `fileId`.
//! - `surrounding_markdown`: Optional [`TextCrdt`] preserving frontmatter and prose outside
//!   the fenced `Drawing` block in `.excalidraw.md` notes.

use super::{
    ApplyResult, CrdtError, EXTERNAL_ACTOR_ID, FRAME_KIND_EXCALIDRAW_SV,
    FRAME_KIND_EXCALIDRAW_UPDATE, MAX_OPS_PER_UPDATE, MAX_UPDATE_BYTES, StateVector,
    text::{TextCrdt, TextUpdate},
    unwrap_frame, validate_no_nul, wrap_frame,
};
use crate::excalidraw::Drawing;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// Per-user viewport keys that MUST never be synced into shared `appState`.
pub const EXCLUDED_VIEWPORT_KEYS: &[&str] = &[
    "scrollX",
    "scrollY",
    "zoom",
    "selectedElementIds",
    "activeTool",
];

const SCENE_PLACEHOLDER: &str = "__RUSTIDIAN_EXCALIDRAW_SCENE_PAYLOAD__";

/// Single Excalidraw element entry in the LWW-Map CRDT.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ElementEntry {
    pub id: String,
    pub version: u64,
    pub version_nonce: u64,
    pub actor_id: u64,
    pub is_deleted: bool,
    pub data: Value,
}

impl ElementEntry {
    fn lww_key(&self) -> (u64, u64, u64) {
        (self.version, self.version_nonce, self.actor_id)
    }
}

/// Deterministic LWW ordering rank for z-order convergence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderRankEntry {
    pub id: String,
    pub rank: String,
    pub clock: u64,
    pub actor_id: u64,
}

impl OrderRankEntry {
    fn lww_key(&self) -> (u64, u64) {
        (self.clock, self.actor_id)
    }
}

/// LWW register entry for a shared `appState` property.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AppStateEntry {
    pub key: String,
    pub clock: u64,
    pub actor_id: u64,
    pub value: Option<Value>,
}

impl AppStateEntry {
    fn lww_key(&self) -> (u64, u64) {
        (self.clock, self.actor_id)
    }
}

/// State vector for [`ExcalidrawCrdt`] synchronization.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcalidrawStateVector {
    pub compaction_epoch: u64,
    pub element_versions: BTreeMap<String, (u64, u64, u64)>,
    pub order_clocks: BTreeMap<String, (u64, u64)>,
    pub app_state_clocks: BTreeMap<String, (u64, u64)>,
    pub file_ids: Vec<String>,
    pub markdown_sv: Option<StateVector>,
}

/// Encodable delta / snapshot for [`ExcalidrawCrdt`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExcalidrawUpdate {
    pub compaction_epoch: u64,
    pub elements: Vec<ElementEntry>,
    pub order_ranks: Vec<OrderRankEntry>,
    pub app_state: Vec<AppStateEntry>,
    pub files: BTreeMap<String, Value>,
    pub markdown_update: Option<TextUpdate>,
}

impl ExcalidrawUpdate {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.elements.is_empty()
            && self.order_ranks.is_empty()
            && self.app_state.is_empty()
            && self.files.is_empty()
            && self
                .markdown_update
                .as_ref()
                .is_none_or(TextUpdate::is_empty)
    }
}

/// Hybrid CRDT for collaborative `.excalidraw` and `.excalidraw.md` documents.
#[derive(Clone, Debug)]
pub struct ExcalidrawCrdt {
    compaction_epoch: u64,
    elements: BTreeMap<String, ElementEntry>,
    order_ranks: BTreeMap<String, OrderRankEntry>,
    element_order: Vec<String>,
    app_state_entries: BTreeMap<String, AppStateEntry>,
    app_state_shared: BTreeMap<String, Value>,
    files: BTreeMap<String, Value>,
    /// Preserved top-level JSON metadata (`type`, `version`, `source`, unknown keys).
    top_level_meta: Map<String, Value>,
    /// Surrounding Markdown CRDT for `.excalidraw.md` notes (`None` for plain `.excalidraw`).
    surrounding_markdown: Option<TextCrdt>,
    /// Original line ending inside the drawing fence (`\r\n` vs `\n`).
    fence_newline: String,
    /// Monotonic logical clock for local order/appState mutations.
    lamport_clock: u64,
}

impl ExcalidrawCrdt {
    /// Seeds an [`ExcalidrawCrdt`] from a `.excalidraw` JSON or `.excalidraw.md` Markdown document.
    pub fn seed_from_source(
        path_is_md: bool,
        source: &str,
        compaction_epoch: u64,
    ) -> Result<Self, CrdtError> {
        validate_no_nul(source)?;
        let drawing = Drawing::parse(source).map_err(CrdtError::ExcalidrawParse)?;
        let root_obj = drawing.data.as_object().ok_or_else(|| {
            CrdtError::ExcalidrawParse("drawing root must be a JSON object".into())
        })?;

        let mut top_level_meta = Map::new();
        for (k, v) in root_obj {
            if !matches!(k.as_str(), "elements" | "appState" | "files") {
                top_level_meta.insert(k.clone(), v.clone());
            }
        }

        let mut elements = BTreeMap::new();
        let mut order_ranks = BTreeMap::new();
        if let Some(arr) = root_obj.get("elements").and_then(Value::as_array) {
            for (idx, elem) in arr.iter().enumerate() {
                let id = elem
                    .get("id")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("__anon_{idx}"));
                let version = elem.get("version").and_then(Value::as_u64).unwrap_or(0);
                let version_nonce = elem
                    .get("versionNonce")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let is_deleted = elem
                    .get("isDeleted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                elements.insert(
                    id.clone(),
                    ElementEntry {
                        id: id.clone(),
                        version,
                        version_nonce,
                        actor_id: EXTERNAL_ACTOR_ID,
                        is_deleted,
                        data: elem.clone(),
                    },
                );
                order_ranks.insert(
                    id.clone(),
                    OrderRankEntry {
                        id,
                        rank: format!("a{:08}", idx * 16),
                        clock: 0,
                        actor_id: EXTERNAL_ACTOR_ID,
                    },
                );
            }
        }

        let mut app_state_entries = BTreeMap::new();
        let mut app_state_shared = BTreeMap::new();
        if let Some(app_obj) = root_obj.get("appState").and_then(Value::as_object) {
            for (k, v) in app_obj {
                if is_excluded_viewport_key(k) {
                    continue;
                }
                app_state_entries.insert(
                    k.clone(),
                    AppStateEntry {
                        key: k.clone(),
                        clock: 0,
                        actor_id: EXTERNAL_ACTOR_ID,
                        value: Some(v.clone()),
                    },
                );
                app_state_shared.insert(k.clone(), v.clone());
            }
        }

        let mut files = BTreeMap::new();
        if let Some(file_obj) = root_obj.get("files").and_then(Value::as_object) {
            for (k, v) in file_obj {
                files.insert(k.clone(), v.clone());
            }
        }

        let (surrounding_markdown, fence_newline) = if path_is_md {
            if let Some(range) = drawing.payload_range() {
                let nl = if source[range.clone()].contains("\r\n") {
                    "\r\n".to_owned()
                } else {
                    "\n".to_owned()
                };
                let template = format!(
                    "{}{SCENE_PLACEHOLDER}{}",
                    &source[..range.start],
                    &source[range.end..]
                );
                (
                    Some(TextCrdt::seed_from_text(&template, compaction_epoch)?),
                    nl,
                )
            } else {
                // Plain JSON passed with path_is_md=true: preserve as bare JSON without wrapper.
                (None, "\n".to_owned())
            }
        } else {
            (None, "\n".to_owned())
        };

        let mut doc = Self {
            compaction_epoch,
            elements,
            order_ranks,
            element_order: Vec::new(),
            app_state_entries,
            app_state_shared,
            files,
            top_level_meta,
            surrounding_markdown,
            fence_newline,
            lamport_clock: 1,
        };
        doc.rebuild_element_order();
        Ok(doc)
    }

    #[must_use]
    pub fn compaction_epoch(&self) -> u64 {
        self.compaction_epoch
    }

    #[must_use]
    pub fn elements(&self) -> &BTreeMap<String, ElementEntry> {
        &self.elements
    }

    #[must_use]
    pub fn element_order(&self) -> &[String] {
        &self.element_order
    }

    #[must_use]
    pub fn app_state_shared(&self) -> &BTreeMap<String, Value> {
        &self.app_state_shared
    }

    #[must_use]
    pub fn files(&self) -> &BTreeMap<String, Value> {
        &self.files
    }

    #[must_use]
    pub fn surrounding_markdown(&self) -> Option<&TextCrdt> {
        self.surrounding_markdown.as_ref()
    }

    pub fn surrounding_markdown_mut(&mut self) -> Option<&mut TextCrdt> {
        self.surrounding_markdown.as_mut()
    }

    /// Applies a local Excalidraw scene JSON snapshot, emitting a compact CRDT delta
    /// for changed/added/deleted elements, z-order updates, shared `appState`, and `files`.
    pub fn apply_local_scene_json(
        &mut self,
        actor_id: u64,
        scene_json: &str,
    ) -> Result<ExcalidrawUpdate, CrdtError> {
        validate_no_nul(scene_json)?;
        let parsed: Value = serde_json::from_str(scene_json)
            .map_err(|e| CrdtError::ExcalidrawParse(e.to_string()))?;
        let obj = parsed
            .as_object()
            .ok_or_else(|| CrdtError::ExcalidrawParse("scene must be a JSON object".into()))?;

        let mut delta = ExcalidrawUpdate {
            compaction_epoch: self.compaction_epoch,
            ..Default::default()
        };

        // 1. Elements diff & tombstone generation.
        let mut seen_ids = Vec::new();
        if let Some(arr) = obj.get("elements").and_then(Value::as_array) {
            for (idx, elem) in arr.iter().enumerate() {
                let id = elem
                    .get("id")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("__anon_{idx}"));
                seen_ids.push(id.clone());

                let mut data = elem.clone();
                let mut version = data.get("version").and_then(Value::as_u64).unwrap_or(1);
                let version_nonce = data
                    .get("versionNonce")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let is_deleted = data
                    .get("isDeleted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);

                let should_emit = match self.elements.get(&id) {
                    None => true,
                    Some(existing) => {
                        if existing.data == data
                            && existing.version == version
                            && existing.version_nonce == version_nonce
                            && existing.is_deleted == is_deleted
                        {
                            false
                        } else {
                            // Guarantee local mutation wins over previous state even if caller
                            // forgot to increment Excalidraw's `version`.
                            if (version, version_nonce, actor_id) <= existing.lww_key() {
                                version = existing.version.saturating_add(1);
                                if let Some(map) = data.as_object_mut() {
                                    map.insert("version".into(), Value::from(version));
                                }
                            }
                            true
                        }
                    }
                };

                if should_emit {
                    let entry = ElementEntry {
                        id: id.clone(),
                        version,
                        version_nonce,
                        actor_id,
                        is_deleted,
                        data,
                    };
                    self.elements.insert(id, entry.clone());
                    delta.elements.push(entry);
                }
            }

            // Emit Excalidraw `isDeleted: true` tombstones for live elements removed from array.
            let removed: Vec<ElementEntry> = self
                .elements
                .values()
                .filter(|e| !e.is_deleted && !seen_ids.iter().any(|id| id == &e.id))
                .cloned()
                .collect();
            for mut entry in removed {
                entry.version = entry.version.saturating_add(1);
                entry.actor_id = actor_id;
                entry.is_deleted = true;
                if let Some(map) = entry.data.as_object_mut() {
                    map.insert("isDeleted".into(), Value::Bool(true));
                    map.insert("version".into(), Value::from(entry.version));
                }
                self.elements.insert(entry.id.clone(), entry.clone());
                delta.elements.push(entry);
            }

            // 2. Z-order ranks update if element ordering changed.
            let current_visible_order: Vec<&str> = self
                .element_order
                .iter()
                .filter(|id| seen_ids.iter().any(|s| s == *id))
                .map(String::as_str)
                .collect();
            let desired_order: Vec<&str> = seen_ids.iter().map(String::as_str).collect();
            let has_unranked = seen_ids.iter().any(|id| !self.order_ranks.contains_key(id));
            if has_unranked || current_visible_order != desired_order {
                self.lamport_clock = self.lamport_clock.saturating_add(1);
                let clock = self.lamport_clock;
                for (pos, id) in seen_ids.iter().enumerate() {
                    let new_rank = format!("a{:08}", pos * 16);
                    let changed = self
                        .order_ranks
                        .get(id)
                        .is_none_or(|cur| cur.rank != new_rank);
                    if changed {
                        let entry = OrderRankEntry {
                            id: id.clone(),
                            rank: new_rank,
                            clock,
                            actor_id,
                        };
                        self.order_ranks.insert(id.clone(), entry.clone());
                        delta.order_ranks.push(entry);
                    }
                }
                self.rebuild_element_order();
            }
        }

        // 3. Shared `appState` (strictly excluding per-user viewport keys).
        if let Some(app_obj) = obj.get("appState").and_then(Value::as_object) {
            for (k, v) in app_obj {
                if is_excluded_viewport_key(k) {
                    continue;
                }
                let changed = self.app_state_shared.get(k) != Some(v);
                if changed {
                    self.lamport_clock = self.lamport_clock.saturating_add(1);
                    let entry = AppStateEntry {
                        key: k.clone(),
                        clock: self.lamport_clock,
                        actor_id,
                        value: Some(v.clone()),
                    };
                    self.app_state_entries.insert(k.clone(), entry.clone());
                    self.app_state_shared.insert(k.clone(), v.clone());
                    delta.app_state.push(entry);
                }
            }
        }

        // 4. Add-only `files` map.
        if let Some(file_obj) = obj.get("files").and_then(Value::as_object) {
            for (k, v) in file_obj {
                if !self.files.contains_key(k) {
                    self.files.insert(k.clone(), v.clone());
                    delta.files.insert(k.clone(), v.clone());
                }
            }
        }

        Ok(delta)
    }

    /// Merges a remote [`ExcalidrawUpdate`] idempotently and commutatively.
    pub fn apply_update(&mut self, update: &ExcalidrawUpdate) -> Result<ApplyResult, CrdtError> {
        let total_ops = update
            .elements
            .len()
            .saturating_add(update.order_ranks.len())
            .saturating_add(update.app_state.len())
            .saturating_add(update.files.len());
        if total_ops > MAX_OPS_PER_UPDATE {
            return Err(CrdtError::TooManyOps {
                count: total_ops,
                max_ops: MAX_OPS_PER_UPDATE,
            });
        }

        let mut changed = false;
        let mut applied_ops = 0usize;
        let mut order_dirty = false;

        for incoming in &update.elements {
            let win = match self.elements.get(&incoming.id) {
                None => true,
                Some(cur) => incoming.lww_key() > cur.lww_key(),
            };
            if win {
                self.elements.insert(incoming.id.clone(), incoming.clone());
                if !self.order_ranks.contains_key(&incoming.id) {
                    self.order_ranks.insert(
                        incoming.id.clone(),
                        OrderRankEntry {
                            id: incoming.id.clone(),
                            rank: format!("z_{}", incoming.id),
                            clock: 0,
                            actor_id: incoming.actor_id,
                        },
                    );
                    order_dirty = true;
                }
                changed = true;
                applied_ops += 1;
            }
        }

        for incoming in &update.order_ranks {
            if incoming.clock >= self.lamport_clock {
                self.lamport_clock = incoming.clock.saturating_add(1);
            }
            let win = match self.order_ranks.get(&incoming.id) {
                None => true,
                Some(cur) => incoming.lww_key() > cur.lww_key(),
            };
            if win {
                self.order_ranks
                    .insert(incoming.id.clone(), incoming.clone());
                order_dirty = true;
                changed = true;
                applied_ops += 1;
            }
        }

        for incoming in &update.app_state {
            if is_excluded_viewport_key(&incoming.key) {
                continue;
            }
            if incoming.clock >= self.lamport_clock {
                self.lamport_clock = incoming.clock.saturating_add(1);
            }
            let win = match self.app_state_entries.get(&incoming.key) {
                None => true,
                Some(cur) => incoming.lww_key() > cur.lww_key(),
            };
            if win {
                self.app_state_entries
                    .insert(incoming.key.clone(), incoming.clone());
                match &incoming.value {
                    Some(v) => {
                        self.app_state_shared
                            .insert(incoming.key.clone(), v.clone());
                    }
                    None => {
                        self.app_state_shared.remove(&incoming.key);
                    }
                }
                changed = true;
                applied_ops += 1;
            }
        }

        for (file_id, file_val) in &update.files {
            if !self.files.contains_key(file_id) {
                self.files.insert(file_id.clone(), file_val.clone());
                changed = true;
                applied_ops += 1;
            }
        }

        let mut buffered_ops = 0usize;
        if let (Some(md_crdt), Some(md_update)) =
            (self.surrounding_markdown.as_mut(), &update.markdown_update)
        {
            let res = md_crdt.apply_update(md_update)?;
            if res.changed {
                changed = true;
            }
            applied_ops += res.applied_ops;
            buffered_ops = res.buffered_ops;
        }

        if order_dirty {
            self.rebuild_element_order();
        }

        Ok(ApplyResult {
            changed,
            applied_ops,
            buffered_ops,
        })
    }

    /// Serializes the converged Excalidraw scene back to exact `.excalidraw` JSON or
    /// `.excalidraw.md` fenced Markdown.
    pub fn serialize(&self) -> Result<String, CrdtError> {
        let mut root = self.top_level_meta.clone();
        let mut elems = Vec::with_capacity(self.element_order.len());
        for id in &self.element_order {
            if let Some(entry) = self.elements.get(id) {
                elems.push(entry.data.clone());
            }
        }
        root.insert("elements".into(), Value::Array(elems));

        let mut app_map = Map::new();
        for (k, v) in &self.app_state_shared {
            app_map.insert(k.clone(), v.clone());
        }
        root.insert("appState".into(), Value::Object(app_map));

        let mut file_map = Map::new();
        for (k, v) in &self.files {
            file_map.insert(k.clone(), v.clone());
        }
        root.insert("files".into(), Value::Object(file_map));

        let pretty_json = serde_json::to_string_pretty(&Value::Object(root))
            .map_err(|e| CrdtError::ExcalidrawParse(e.to_string()))?;

        match &self.surrounding_markdown {
            None => Ok(pretty_json),
            Some(md_crdt) => {
                let nl = &self.fence_newline;
                let formatted = if nl == "\r\n" {
                    pretty_json.replace('\n', "\r\n")
                } else {
                    pretty_json
                };
                let fenced = format!("```json{nl}{formatted}{nl}");
                let template = md_crdt.text();
                if template.contains(SCENE_PLACEHOLDER) {
                    Ok(template.replacen(SCENE_PLACEHOLDER, &fenced, 1))
                } else {
                    Ok(format!("{template}{nl}{fenced}```{nl}"))
                }
            }
        }
    }

    #[must_use]
    pub fn state_vector(&self) -> ExcalidrawStateVector {
        ExcalidrawStateVector {
            compaction_epoch: self.compaction_epoch,
            element_versions: self
                .elements
                .iter()
                .map(|(id, e)| (id.clone(), e.lww_key()))
                .collect(),
            order_clocks: self
                .order_ranks
                .iter()
                .map(|(id, o)| (id.clone(), o.lww_key()))
                .collect(),
            app_state_clocks: self
                .app_state_entries
                .iter()
                .map(|(k, a)| (k.clone(), a.lww_key()))
                .collect(),
            file_ids: self.files.keys().cloned().collect(),
            markdown_sv: self
                .surrounding_markdown
                .as_ref()
                .map(TextCrdt::state_vector),
        }
    }

    #[must_use]
    pub fn encode_state_vector(&self) -> Vec<u8> {
        let payload = serde_json::to_vec(&self.state_vector()).unwrap_or_default();
        wrap_frame(FRAME_KIND_EXCALIDRAW_SV, &payload)
    }

    pub fn decode_state_vector(bytes: &[u8]) -> Result<ExcalidrawStateVector, CrdtError> {
        let payload = unwrap_frame(bytes, FRAME_KIND_EXCALIDRAW_SV, MAX_UPDATE_BYTES)?;
        serde_json::from_slice(payload).map_err(|e| CrdtError::MalformedFrame(e.to_string()))
    }

    #[must_use]
    pub fn encode_diff_since(&self, remote_sv: &ExcalidrawStateVector) -> ExcalidrawUpdate {
        let elements = self
            .elements
            .values()
            .filter(|e| {
                remote_sv
                    .element_versions
                    .get(&e.id)
                    .is_none_or(|&rk| e.lww_key() > rk)
            })
            .cloned()
            .collect();

        let order_ranks = self
            .order_ranks
            .values()
            .filter(|o| {
                remote_sv
                    .order_clocks
                    .get(&o.id)
                    .is_none_or(|&rk| o.lww_key() > rk)
            })
            .cloned()
            .collect();

        let app_state = self
            .app_state_entries
            .values()
            .filter(|a| {
                remote_sv
                    .app_state_clocks
                    .get(&a.key)
                    .is_none_or(|&rk| a.lww_key() > rk)
            })
            .cloned()
            .collect();

        let files = self
            .files
            .iter()
            .filter(|(k, _)| !remote_sv.file_ids.iter().any(|rf| rf == *k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();

        let markdown_update = self.surrounding_markdown.as_ref().map(|md| {
            let empty = StateVector::default();
            let sv = remote_sv.markdown_sv.as_ref().unwrap_or(&empty);
            md.encode_diff_since(sv)
        });

        ExcalidrawUpdate {
            compaction_epoch: self.compaction_epoch,
            elements,
            order_ranks,
            app_state,
            files,
            markdown_update,
        }
    }

    #[must_use]
    pub fn encode_update_bytes(update: &ExcalidrawUpdate) -> Vec<u8> {
        let payload = serde_json::to_vec(update).unwrap_or_default();
        wrap_frame(FRAME_KIND_EXCALIDRAW_UPDATE, &payload)
    }

    pub fn decode_update_bytes(
        bytes: &[u8],
        max_bytes: usize,
    ) -> Result<ExcalidrawUpdate, CrdtError> {
        let effective_max = max_bytes.min(MAX_UPDATE_BYTES);
        let payload = unwrap_frame(bytes, FRAME_KIND_EXCALIDRAW_UPDATE, effective_max)?;
        let update: ExcalidrawUpdate = serde_json::from_slice(payload)
            .map_err(|e| CrdtError::MalformedFrame(e.to_string()))?;
        let total_ops = update
            .elements
            .len()
            .saturating_add(update.order_ranks.len())
            .saturating_add(update.app_state.len())
            .saturating_add(update.files.len());
        if total_ops > MAX_OPS_PER_UPDATE {
            return Err(CrdtError::TooManyOps {
                count: total_ops,
                max_ops: MAX_OPS_PER_UPDATE,
            });
        }
        Ok(update)
    }

    fn rebuild_element_order(&mut self) {
        let mut keys: Vec<(&str, &str)> = self
            .elements
            .keys()
            .map(|id| {
                let rank = self
                    .order_ranks
                    .get(id)
                    .map_or(id.as_str(), |o| o.rank.as_str());
                (rank, id.as_str())
            })
            .collect();
        keys.sort_unstable();
        self.element_order = keys.into_iter().map(|(_, id)| id.to_owned()).collect();
    }
}

/// Returns `true` if `key` is a per-user viewport property excluded from shared `appState`.
#[must_use]
pub fn is_excluded_viewport_key(key: &str) -> bool {
    EXCLUDED_VIEWPORT_KEYS.contains(&key)
}
