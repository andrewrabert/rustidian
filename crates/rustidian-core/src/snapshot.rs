//! Immutable, `Arc`-shared vault snapshots and content-hash revisions.
//!
//! Every synchronous UI render pass reads strictly from `&VaultSnapshot` without
//! touching the filesystem or the network. Local vaults populate
//! [`NodeTimestamps`] once during snapshot construction; remote clients build
//! identical snapshots via [`VaultSnapshot::from_parts`].

use crate::vault::{
    LinkedMention, Vault, is_markdown, is_text_document, linked_mention, reference_spans,
};
use rustidian_protocol::{NodeTimestamps, Revision, VaultIdentity, VaultPath};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    path::{Component, Path, PathBuf},
    sync::{Arc, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

/// Compute the lowercase 64-character hexadecimal SHA-256 digest of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Compute a canonical content-addressed [`Revision`] token (`"sha256:<hex>"`).
#[must_use]
pub fn sha256_revision(bytes: &[u8]) -> Revision {
    Revision::new(format!("sha256:{}", sha256_hex(bytes)))
}

/// Convert a relative filesystem path into a validated POSIX [`VaultPath`].
pub fn path_to_vault_path(path: &Path) -> Option<VaultPath> {
    let mut segments = Vec::new();
    for component in path.components() {
        let Component::Normal(segment) = component else {
            return None;
        };
        segments.push(segment.to_str()?);
    }
    if segments.is_empty() {
        return None;
    }
    VaultPath::new(segments.join("/")).ok()
}

fn system_time_to_ms(time: SystemTime) -> Option<i64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => i64::try_from(duration.as_millis()).ok(),
        Err(error) => {
            let before = error.duration().as_millis();
            i64::try_from(before).ok().and_then(i64::checked_neg)
        }
    }
}

fn read_node_timestamps(root: &Path, relative: &Path) -> NodeTimestamps {
    let Ok(meta) = std::fs::symlink_metadata(root.join(relative)) else {
        return NodeTimestamps::default();
    };
    if !meta.is_file() {
        return NodeTimestamps::default();
    }
    NodeTimestamps {
        created_ms: meta.created().ok().and_then(system_time_to_ms),
        modified_ms: meta.modified().ok().and_then(system_time_to_ms),
        size_bytes: meta.len(),
    }
}

/// One note inside an immutable [`VaultSnapshot`].
#[derive(Clone, Debug)]
pub struct NoteEntry {
    pub path: VaultPath,
    pub revision: Option<Revision>,
    /// `None` during Phase 1 (path-only listing before the content index runs).
    pub text: Option<Arc<str>>,
    pub aliases: Arc<[String]>,
    pub tags: Arc<[String]>,
    pub timestamps: NodeTimestamps,
    folded: OnceLock<String>,
}

impl NoteEntry {
    #[must_use]
    pub fn new(
        path: VaultPath,
        revision: Option<Revision>,
        text: Option<Arc<str>>,
        aliases: Arc<[String]>,
        tags: Arc<[String]>,
        timestamps: NodeTimestamps,
    ) -> Self {
        Self {
            path,
            revision,
            text,
            aliases,
            tags,
            timestamps,
            folded: OnceLock::new(),
        }
    }

    /// Build a content-indexed [`NoteEntry`] by analyzing Markdown metadata and
    /// hashing `text` for its revision token.
    #[must_use]
    pub fn from_text(
        path: VaultPath,
        text: impl Into<Arc<str>>,
        timestamps: NodeTimestamps,
    ) -> Self {
        let text: Arc<str> = text.into();
        let revision = sha256_revision(text.as_bytes());
        let metadata = crate::metadata::analyze(&text);
        Self::new(
            path,
            Some(revision),
            Some(text),
            Arc::from(metadata.aliases),
            Arc::from(metadata.tags),
            timestamps,
        )
    }

    /// Build a path-only [`NoteEntry`] before note contents are loaded.
    #[must_use]
    pub fn path_only(
        path: VaultPath,
        revision: Option<Revision>,
        timestamps: NodeTimestamps,
    ) -> Self {
        Self::new(
            path,
            revision,
            None,
            Arc::from([]),
            Arc::from([]),
            timestamps,
        )
    }

    /// Lazily computed lowercase note text for case-insensitive search.
    pub fn folded_text(&self) -> &str {
        self.folded
            .get_or_init(|| self.text.as_deref().unwrap_or("").to_lowercase())
    }

    /// Display title (filename stem for `.md`, full filename otherwise).
    #[must_use]
    pub fn title(&self) -> String {
        crate::vault::file_title(Path::new(self.path.as_str()))
    }
}

/// Immutable, `Arc`-shared vault view installed atomically on the UI thread.
///
/// Every synchronous render pass reads strictly from `&VaultSnapshot` — never
/// from disk or network.
#[derive(Debug)]
pub struct VaultSnapshot {
    pub identity: VaultIdentity,
    pub snapshot_revision: u64,
    pub content_indexed: bool,
    pub notes: Vec<Arc<NoteEntry>>,
    pub attachments: Vec<VaultPath>,
    pub folders: Vec<VaultPath>,
    pub busy_notes: Vec<VaultPath>,
    pub timestamps: HashMap<VaultPath, NodeTimestamps>,
    pub warnings: Vec<String>,
    paths: HashMap<VaultPath, usize>,
    names: HashMap<String, Vec<usize>>,
    incoming: OnceLock<HashMap<VaultPath, Vec<usize>>>,
}

impl VaultSnapshot {
    /// Construct an immutable snapshot from pre-assembled parts (used by both
    /// local snapshot creation and remote server responses).
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn from_parts(
        identity: VaultIdentity,
        snapshot_revision: u64,
        content_indexed: bool,
        notes: Vec<Arc<NoteEntry>>,
        attachments: Vec<VaultPath>,
        folders: Vec<VaultPath>,
        busy_notes: Vec<VaultPath>,
        mut timestamps: HashMap<VaultPath, NodeTimestamps>,
        warnings: Vec<String>,
    ) -> Self {
        let mut paths = HashMap::with_capacity(notes.len());
        let mut names: HashMap<String, Vec<usize>> = HashMap::with_capacity(notes.len());
        for (index, note) in notes.iter().enumerate() {
            paths.insert(note.path.clone(), index);
            if let Some(name) = note.path.file_name() {
                names.entry(name.to_owned()).or_default().push(index);
            }
            timestamps
                .entry(note.path.clone())
                .or_insert(note.timestamps);
        }
        Self {
            identity,
            snapshot_revision,
            content_indexed,
            notes,
            attachments,
            folders,
            busy_notes,
            timestamps,
            warnings,
            paths,
            names,
            incoming: OnceLock::new(),
        }
    }

    /// Snapshot a local [`Vault`], populating [`NodeTimestamps`] from disk
    /// metadata once during construction so render frames never call `fs::metadata`.
    #[must_use]
    pub fn from_local_vault(identity: VaultIdentity, vault: &Vault) -> Self {
        let content_indexed = vault.content_indexed();
        let mut timestamps = HashMap::with_capacity(vault.notes.len() + vault.attachments.len());
        let mut notes = Vec::with_capacity(vault.notes.len());
        for note in &vault.notes {
            let Some(path) = path_to_vault_path(&note.path) else {
                continue;
            };
            let ts = read_node_timestamps(&vault.root, &note.path);
            timestamps.insert(path.clone(), ts);
            let entry = if content_indexed {
                NoteEntry::new(
                    path,
                    Some(sha256_revision(note.text.as_bytes())),
                    Some(Arc::<str>::from(note.text.as_str())),
                    Arc::from(note.aliases.as_slice()),
                    Arc::from(note.tags.as_slice()),
                    ts,
                )
            } else {
                NoteEntry::path_only(path, None, ts)
            };
            notes.push(Arc::new(entry));
        }

        let mut attachments = Vec::with_capacity(vault.attachments.len());
        for attachment in &vault.attachments {
            let Some(path) = path_to_vault_path(attachment) else {
                continue;
            };
            let ts = read_node_timestamps(&vault.root, attachment);
            timestamps.insert(path.clone(), ts);
            attachments.push(path);
        }

        let folders = vault
            .folders
            .iter()
            .filter_map(|folder| path_to_vault_path(folder))
            .collect();
        let busy_notes = vault
            .busy_notes()
            .iter()
            .filter_map(|busy| path_to_vault_path(busy))
            .collect();

        Self::from_parts(
            identity,
            vault.revision(),
            content_indexed,
            notes,
            attachments,
            folders,
            busy_notes,
            timestamps,
            vault.warnings.clone(),
        )
    }

    #[must_use]
    pub fn revision(&self) -> u64 {
        self.snapshot_revision
    }

    #[must_use]
    pub fn content_indexed(&self) -> bool {
        self.content_indexed
    }

    #[must_use]
    pub fn contains_note(&self, path: &VaultPath) -> bool {
        self.paths.contains_key(path)
    }

    #[must_use]
    pub fn note(&self, path: &VaultPath) -> Option<&NoteEntry> {
        self.paths
            .get(path)
            .map(|&index| self.notes[index].as_ref())
    }

    #[must_use]
    pub fn note_arc(&self, path: &VaultPath) -> Option<Arc<NoteEntry>> {
        self.paths
            .get(path)
            .map(|&index| Arc::clone(&self.notes[index]))
    }

    #[must_use]
    pub fn timestamps(&self, path: &VaultPath) -> Option<NodeTimestamps> {
        self.timestamps.get(path).copied()
    }

    /// Resolve a Markdown or wikilink note target relative to `from` without
    /// touching the filesystem.
    #[must_use]
    pub fn resolve_link(&self, from: &VaultPath, target: &str) -> Option<VaultPath> {
        let target = target.split('|').next()?.split('#').next()?.trim();
        if target.is_empty() {
            return Some(from.clone());
        }
        self.resolve_note_target(from, target).or_else(|| {
            crate::paths::decode(target)
                .filter(|decoded| decoded != target)
                .and_then(|decoded| self.resolve_note_target(from, &decoded))
        })
    }

    fn resolve_note_target(&self, from: &VaultPath, target: &str) -> Option<VaultPath> {
        let resolved = Vault::resolve_note_path(
            Path::new(from.as_str()),
            target,
            |candidate| {
                let Some(vp) = path_to_vault_path(candidate) else {
                    return false;
                };
                self.paths.contains_key(&vp)
                    || (!is_markdown(candidate)
                        && is_text_document(candidate)
                        && self.attachments.contains(&vp))
            },
            |name| {
                let matching = self.names.get(name.to_str()?)?;
                (matching.len() == 1).then(|| PathBuf::from(self.notes[matching[0]].path.as_str()))
            },
        )?;
        path_to_vault_path(&resolved)
    }

    /// Resolve a media attachment target relative to `from` into a vault-relative
    /// [`VaultPath`] without touching the filesystem.
    #[must_use]
    pub fn resolve_attachment(&self, from: &VaultPath, target: &str) -> Option<VaultPath> {
        let target = target.split('|').next()?.split('#').next()?.trim();
        let decoded = crate::paths::decode(target)?;
        let target_path = Path::new(&decoded);
        if target_path.is_absolute() || !crate::assets::is_media(target_path) {
            return None;
        }
        let from_parent = Path::new(from.as_str()).parent().unwrap_or(Path::new(""));
        let sibling = crate::paths::normalise(&from_parent.join(target_path))
            .and_then(|path| path_to_vault_path(&path));
        let root = crate::paths::normalise(target_path).and_then(|path| path_to_vault_path(&path));
        if let Some(path) = sibling.filter(|path| self.attachments.contains(path)) {
            return Some(path);
        }
        if let Some(path) = root.filter(|path| self.attachments.contains(path)) {
            return Some(path);
        }
        if target_path.components().count() != 1 {
            return None;
        }
        let wanted = target_path.file_name()?.to_str()?;
        let mut matches = self
            .attachments
            .iter()
            .filter(|path| path.file_name() == Some(wanted));
        let first = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        Some(first.clone())
    }

    /// Resolve a target as either an indexed attachment or an indexed note.
    #[must_use]
    pub fn resolve_destination(&self, from: &VaultPath, target: &str) -> Option<VaultPath> {
        self.resolve_attachment(from, target)
            .or_else(|| self.resolve_link(from, target))
    }

    fn incoming_index(&self) -> &HashMap<VaultPath, Vec<usize>> {
        self.incoming.get_or_init(|| {
            let mut incoming: HashMap<VaultPath, Vec<usize>> = HashMap::new();
            for (index, note) in self.notes.iter().enumerate() {
                let Some(text) = note.text.as_deref() else {
                    continue;
                };
                let mut targets = HashSet::new();
                for (_, link) in reference_spans(text) {
                    if let Some(target) = self.resolve_destination(&note.path, &link)
                        && target != note.path
                    {
                        targets.insert(target);
                    }
                }
                for target in targets {
                    incoming.entry(target).or_default().push(index);
                }
            }
            incoming
        })
    }

    /// All notes that contain at least one link to `target` (excluding self-links).
    #[must_use]
    pub fn backlink_notes(&self, target: &VaultPath) -> Vec<&NoteEntry> {
        self.incoming_index()
            .get(target)
            .into_iter()
            .flatten()
            .map(|&index| self.notes[index].as_ref())
            .collect()
    }

    /// Every linked mention targeting `target` across the indexed snapshot.
    #[must_use]
    pub fn backlinks(&self, target: &VaultPath) -> Vec<LinkedMention> {
        self.backlinks_with_open(target, &[])
    }

    /// Every linked mention targeting `target`, overlaying unsaved open buffers
    /// over their indexed snapshot copies.
    #[must_use]
    pub fn backlinks_with_open(
        &self,
        target: &VaultPath,
        open: &[(&VaultPath, &str)],
    ) -> Vec<LinkedMention> {
        let mut sources: HashMap<VaultPath, &str> = self
            .backlink_notes(target)
            .into_iter()
            .filter_map(|note| Some((note.path.clone(), note.text.as_deref()?)))
            .collect();
        for &(from, text) in open {
            if from != target && !from.is_root() {
                sources.insert(from.clone(), text);
            }
        }
        let mut mentions = Vec::new();
        for (from, text) in sources {
            if &from == target {
                continue;
            }
            for (range, link) in reference_spans(text) {
                if self.resolve_destination(&from, &link).as_ref() != Some(target) {
                    continue;
                }
                mentions.push(linked_mention(PathBuf::from(from.as_str()), text, range));
            }
        }
        mentions.sort_by(|a, b| {
            a.path
                .cmp(&b.path)
                .then_with(|| a.range.start.cmp(&b.range.start))
        });
        mentions
    }

    /// Build a pure fuzzy filename/alias matcher from this snapshot.
    #[must_use]
    pub fn file_matcher(&self) -> crate::search::FileMatcher {
        crate::search::FileMatcher::from_snapshot(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustidian_protocol::{ServerId, VaultCapabilities, VaultId};

    fn demo_vault_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../demo-vault")
    }

    fn demo_identity() -> VaultIdentity {
        VaultIdentity {
            id: VaultId::new("demo-vault"),
            name: "demo-vault".into(),
            server_id: ServerId::local(),
            capabilities: VaultCapabilities::local_desktop(),
        }
    }

    #[test]
    fn sha256_hex_and_revision_match_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_revision(b"hello\n"),
            Revision::new(
                "sha256:5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03"
            )
        );
    }

    #[test]
    fn snapshot_from_demo_vault_populates_notes_attachments_timestamps_and_revisions() {
        let vault = Vault::open(&demo_vault_root()).expect("open demo-vault read-only");
        let snapshot = VaultSnapshot::from_local_vault(demo_identity(), &vault);

        assert_eq!(snapshot.revision(), vault.revision());
        assert!(snapshot.content_indexed());
        assert_eq!(snapshot.notes.len(), vault.notes.len());
        assert_eq!(snapshot.attachments.len(), vault.attachments.len());
        assert_eq!(snapshot.folders.len(), vault.folders.len());

        let home = VaultPath::new("Home.md").unwrap();
        let first_steps = VaultPath::new("Notes/First steps.md").unwrap();
        let dawn = VaultPath::new("Images/Dawn.png").unwrap();

        assert!(snapshot.contains_note(&home));
        assert!(snapshot.contains_note(&first_steps));
        assert!(!snapshot.contains_note(&dawn));
        assert!(snapshot.attachments.contains(&dawn));

        let home_entry = snapshot.note(&home).expect("Home.md in snapshot");
        let home_text = home_entry.text.as_deref().expect("indexed text");
        assert_eq!(
            home_entry.revision,
            Some(sha256_revision(home_text.as_bytes()))
        );
        assert!(home_entry.timestamps.size_bytes > 0);
        assert!(home_entry.timestamps.modified_ms.is_some());
        assert_eq!(snapshot.timestamps(&home), Some(home_entry.timestamps));

        let dawn_ts = snapshot
            .timestamps(&dawn)
            .expect("attachment timestamps pre-populated");
        assert!(dawn_ts.size_bytes > 0);
        assert!(dawn_ts.modified_ms.is_some());

        assert!(home_entry.folded_text().contains("a little room to think"));
        assert_eq!(home_entry.title(), "Home");
    }

    #[test]
    fn snapshot_from_listing_preserves_paths_and_timestamps_without_content() {
        let listing =
            Vault::list_cancellable(&demo_vault_root(), false, || false).expect("list demo-vault");
        let vault = Vault::from_listing(&listing);
        let snapshot = VaultSnapshot::from_local_vault(demo_identity(), &vault);

        assert!(!snapshot.content_indexed());
        let home = VaultPath::new("Home.md").unwrap();
        let entry = snapshot.note(&home).expect("Home.md listed");
        assert!(entry.text.is_none());
        assert!(entry.revision.is_none());
        assert!(entry.timestamps.size_bytes > 0);
        assert_eq!(
            snapshot.resolve_link(&home, "Notes/First steps"),
            Some(VaultPath::new("Notes/First steps.md").unwrap())
        );
        assert!(snapshot.backlinks(&home).is_empty());
    }

    #[test]
    fn snapshot_resolves_links_and_attachments_purely() {
        let vault = Vault::open(&demo_vault_root()).expect("open demo-vault read-only");
        let snapshot = VaultSnapshot::from_local_vault(demo_identity(), &vault);

        let home = VaultPath::new("Home.md").unwrap();
        let first_steps = VaultPath::new("Notes/First steps.md").unwrap();
        let connected = VaultPath::new("Notes/Connected thinking.md").unwrap();
        let dawn = VaultPath::new("Images/Dawn.png").unwrap();

        // Full path, alias, fragment, percent-encoding, and unique short name.
        assert_eq!(
            snapshot.resolve_link(&home, "Notes/First steps|First steps"),
            Some(first_steps.clone())
        );
        assert_eq!(
            snapshot.resolve_link(&home, "Notes/First%20steps#Move around"),
            Some(first_steps.clone())
        );
        assert_eq!(
            snapshot.resolve_link(&home, "First steps"),
            Some(first_steps.clone())
        );
        // Sibling resolution from inside Notes/.
        assert_eq!(
            snapshot.resolve_link(&first_steps, "Connected thinking"),
            Some(connected)
        );
        // Self-fragment resolves to current note.
        assert_eq!(
            snapshot.resolve_link(&home, "#Try it here"),
            Some(home.clone())
        );
        // Attachment resolution by relative path and unique filename.
        assert_eq!(
            snapshot.resolve_attachment(&home, "Images/Dawn.png"),
            Some(dawn.clone())
        );
        assert_eq!(
            snapshot.resolve_attachment(&first_steps, "Dawn.png"),
            Some(dawn)
        );
        assert_eq!(snapshot.resolve_attachment(&home, "Missing.png"), None);
    }

    #[test]
    fn snapshot_computes_backlinks_and_overlays_open_buffers() {
        let vault = Vault::open(&demo_vault_root()).expect("open demo-vault read-only");
        let snapshot = VaultSnapshot::from_local_vault(demo_identity(), &vault);

        let home = VaultPath::new("Home.md").unwrap();
        let first_steps = VaultPath::new("Notes/First steps.md").unwrap();
        let dawn = VaultPath::new("Images/Dawn.png").unwrap();

        let to_first_steps = snapshot.backlinks(&first_steps);
        assert!(
            to_first_steps
                .iter()
                .any(|mention| mention.path == Path::new("Home.md"))
        );

        let to_home = snapshot.backlinks(&home);
        assert!(
            to_home
                .iter()
                .any(|mention| mention.path == Path::new("Notes/First steps.md"))
        );

        let to_dawn = snapshot.backlinks(&dawn);
        assert!(
            to_dawn
                .iter()
                .any(|mention| mention.path == Path::new("Home.md"))
        );

        // Open draft adds a new mention without touching disk or snapshot notes.
        let project = VaultPath::new("Projects/Native notebook.md").unwrap();
        let with_draft =
            snapshot.backlinks_with_open(&home, &[(&project, "Draft linking back to [[Home]].")]);
        assert!(
            with_draft
                .iter()
                .any(|mention| mention.path == Path::new("Projects/Native notebook.md"))
        );
    }

    #[test]
    fn snapshot_from_parts_supports_remote_construction() {
        let alpha = VaultPath::new("Alpha.md").unwrap();
        let beta = VaultPath::new("Folder/Beta.md").unwrap();
        let pic = VaultPath::new("Assets/chart.png").unwrap();
        let ts = NodeTimestamps {
            created_ms: Some(1_700_000_000_000),
            modified_ms: Some(1_700_000_100_000),
            size_bytes: 42,
        };

        let notes = vec![
            Arc::new(NoteEntry::from_text(
                alpha.clone(),
                "---\naliases: [Start]\n---\nSee [[Beta]] and ![chart](Assets/chart.png).",
                ts,
            )),
            Arc::new(NoteEntry::from_text(beta.clone(), "Back to [[Alpha]].", ts)),
        ];
        let mut timestamps = HashMap::new();
        timestamps.insert(pic.clone(), ts);

        let snapshot = VaultSnapshot::from_parts(
            demo_identity(),
            7,
            true,
            notes,
            vec![pic.clone()],
            vec![
                VaultPath::new("Assets").unwrap(),
                VaultPath::new("Folder").unwrap(),
            ],
            Vec::new(),
            timestamps,
            Vec::new(),
        );

        assert_eq!(snapshot.revision(), 7);
        assert!(snapshot.content_indexed());
        assert_eq!(snapshot.resolve_link(&alpha, "Beta"), Some(beta.clone()));
        assert_eq!(
            snapshot.resolve_attachment(&beta, "chart.png"),
            Some(pic.clone())
        );
        assert_eq!(snapshot.backlinks(&beta).len(), 1);
        assert_eq!(snapshot.backlinks(&beta)[0].path, Path::new("Alpha.md"));
        assert_eq!(snapshot.timestamps(&alpha), Some(ts));
        assert_eq!(snapshot.timestamps(&pic), Some(ts));

        let mut matcher = snapshot.file_matcher();
        let ranked = matcher.rank("Start", 5);
        assert_eq!(
            ranked.first().map(PathBuf::as_path),
            Some(Path::new("Alpha.md"))
        );
    }
}
