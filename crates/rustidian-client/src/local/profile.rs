//! Local [`ProfileClient`] persisting user preferences, custom CSS, hotkeys,
//! home note, frecency, and Drawboard library under `<state_dir>/profile/`.

use crate::{
    error::ClientError,
    traits::{BoxFuture, ProfileClient},
};
use rustidian_core::snapshot::sha256_revision;
use rustidian_protocol::{
    DrawingLibraryDto, FrecencyDto, FrecencyEntryDto, FrecencyRecordRequest, HomeNoteDto,
    HomeNoteTargetDto, HotkeysDto, ProfilePreferencesDto, ProfilePreferencesPatch, ThemeCssDto,
    VaultId, VaultPath,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::RwLock,
};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct StoredFrecencyRecord {
    count: u64,
    last_opened_epoch: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct StoredFrecency {
    /// Keyed by `(vault_id, path)` encoded as `"<vault_id>\t<path>"`.
    entries: BTreeMap<String, StoredFrecencyRecord>,
}

/// Local filesystem-backed [`ProfileClient`] rooted at an injectable `state_dir`.
pub struct LocalProfileClient {
    profile_dir: PathBuf,
    lock: RwLock<()>,
}

impl LocalProfileClient {
    #[must_use]
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            profile_dir: state_dir.into().join("profile"),
            lock: RwLock::new(()),
        }
    }

    fn prefs_path(&self) -> PathBuf {
        self.profile_dir.join("preferences.json")
    }

    fn theme_css_path(&self) -> PathBuf {
        self.profile_dir.join("theme.css")
    }

    fn hotkeys_path(&self) -> PathBuf {
        self.profile_dir.join("hotkeys.json")
    }

    fn home_note_path(&self) -> PathBuf {
        self.profile_dir.join("home-note.json")
    }

    fn frecency_path(&self) -> PathBuf {
        self.profile_dir.join("frecency.json")
    }

    fn drawing_library_path(&self) -> PathBuf {
        self.profile_dir.join("drawing-library.excalidrawlib")
    }

    fn read_bytes_or_empty(path: &Path) -> Result<Vec<u8>, ClientError> {
        match fs::read(path) {
            Ok(bytes) => Ok(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(ClientError::from(e)),
        }
    }

    fn write_atomic(&self, path: &Path, bytes: &[u8]) -> Result<(), ClientError> {
        fs::create_dir_all(&self.profile_dir)?;
        let mut temp = tempfile::NamedTempFile::new_in(&self.profile_dir)?;
        temp.write_all(bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(path)
            .map_err(|e| ClientError::Io(e.error.to_string()))?;
        Ok(())
    }
}

fn merge_preferences(base: &mut ProfilePreferencesPatch, patch: ProfilePreferencesPatch) {
    if patch.palette.is_some() {
        base.palette = patch.palette;
    }
    if patch.appearance.is_some() {
        base.appearance = patch.appearance;
    }
    if patch.button_outlines.is_some() {
        base.button_outlines = patch.button_outlines;
    }
    if let Some(fonts) = patch.fonts {
        let target = base.fonts.get_or_insert_with(Default::default);
        if fonts.ui.is_some() {
            target.ui = fonts.ui;
        }
        if fonts.text.is_some() {
            target.text = fonts.text;
        }
        if fonts.monospace.is_some() {
            target.monospace = fonts.monospace;
        }
    }
    if patch.font_size.is_some() {
        base.font_size = patch.font_size;
    }
    if patch.math_percent.is_some() {
        base.math_percent = patch.math_percent;
    }
    if patch.autosave.is_some() {
        base.autosave = patch.autosave;
    }
    if patch.autosave_delay_ms.is_some() {
        base.autosave_delay_ms = patch.autosave_delay_ms;
    }
    if patch.confirm_trash.is_some() {
        base.confirm_trash = patch.confirm_trash;
    }
    if let Some(editor) = patch.editor {
        let target = base.editor.get_or_insert_with(Default::default);
        if editor.default_view.is_some() {
            target.default_view = editor.default_view;
        }
        if editor.readable_line_length.is_some() {
            target.readable_line_length = editor.readable_line_length;
        }
        if editor.line_numbers.is_some() {
            target.line_numbers = editor.line_numbers;
        }
        if editor.tab_size.is_some() {
            target.tab_size = editor.tab_size;
        }
        if editor.spellcheck.is_some() {
            target.spellcheck = editor.spellcheck;
        }
    }
    if patch.ribbon_shortcuts.is_some() {
        base.ribbon_shortcuts = patch.ribbon_shortcuts;
    }
    if patch.sidebar_layout.is_some() {
        base.sidebar_layout = patch.sidebar_layout;
    }
}

/// Frecency half-life decay (matching `rustidian_core::frecency`: 14-day half-life).
fn frecency_score(count: u64, last_opened_epoch: i64, now_epoch: i64) -> f64 {
    let age_secs = now_epoch.saturating_sub(last_opened_epoch).max(0) as f64;
    let half_life_secs = 14.0 * 86_400.0;
    let decay = 0.5_f64.powf(age_secs / half_life_secs);
    (count as f64) * decay
}

impl ProfileClient for LocalProfileClient {
    fn get_preferences(&self) -> BoxFuture<'_, Result<ProfilePreferencesDto, ClientError>> {
        let result = (|| -> Result<ProfilePreferencesDto, ClientError> {
            let _g = self.lock.read().unwrap_or_else(|e| e.into_inner());
            let raw = Self::read_bytes_or_empty(&self.prefs_path())?;
            if raw.is_empty() {
                return Ok(ProfilePreferencesDto {
                    revision: sha256_revision(b"{}"),
                    preferences: ProfilePreferencesPatch::default(),
                });
            }
            let preferences: ProfilePreferencesPatch = serde_json::from_slice(&raw)?;
            Ok(ProfilePreferencesDto {
                revision: sha256_revision(&raw),
                preferences,
            })
        })();
        Box::pin(async move { result })
    }

    fn patch_preferences(
        &self,
        patch: ProfilePreferencesPatch,
    ) -> BoxFuture<'_, Result<ProfilePreferencesDto, ClientError>> {
        let result = (|| -> Result<ProfilePreferencesDto, ClientError> {
            let _g = self.lock.write().unwrap_or_else(|e| e.into_inner());
            let raw = Self::read_bytes_or_empty(&self.prefs_path())?;
            let mut current: ProfilePreferencesPatch = if raw.is_empty() {
                ProfilePreferencesPatch::default()
            } else {
                serde_json::from_slice(&raw)?
            };
            merge_preferences(&mut current, patch);
            let serialized = serde_json::to_vec_pretty(&current)?;
            self.write_atomic(&self.prefs_path(), &serialized)?;
            Ok(ProfilePreferencesDto {
                revision: sha256_revision(&serialized),
                preferences: current,
            })
        })();
        Box::pin(async move { result })
    }

    fn get_theme_css(&self) -> BoxFuture<'_, Result<ThemeCssDto, ClientError>> {
        let result = (|| -> Result<ThemeCssDto, ClientError> {
            let _g = self.lock.read().unwrap_or_else(|e| e.into_inner());
            let raw = Self::read_bytes_or_empty(&self.theme_css_path())?;
            let css = String::from_utf8(raw.clone())
                .map_err(|e| ClientError::Protocol(format!("invalid UTF-8 theme CSS: {e}")))?;
            Ok(ThemeCssDto {
                revision: sha256_revision(&raw),
                css,
            })
        })();
        Box::pin(async move { result })
    }

    fn put_theme_css(&self, css: String) -> BoxFuture<'_, Result<ThemeCssDto, ClientError>> {
        let result = (|| -> Result<ThemeCssDto, ClientError> {
            let _g = self.lock.write().unwrap_or_else(|e| e.into_inner());
            self.write_atomic(&self.theme_css_path(), css.as_bytes())?;
            Ok(ThemeCssDto {
                revision: sha256_revision(css.as_bytes()),
                css,
            })
        })();
        Box::pin(async move { result })
    }

    fn get_hotkeys(&self) -> BoxFuture<'_, Result<HotkeysDto, ClientError>> {
        let result = (|| -> Result<HotkeysDto, ClientError> {
            let _g = self.lock.read().unwrap_or_else(|e| e.into_inner());
            let raw = Self::read_bytes_or_empty(&self.hotkeys_path())?;
            if raw.is_empty() {
                return Ok(HotkeysDto {
                    revision: sha256_revision(b"{}"),
                    bindings: BTreeMap::new(),
                });
            }
            let bindings: BTreeMap<String, Vec<String>> = serde_json::from_slice(&raw)?;
            Ok(HotkeysDto {
                revision: sha256_revision(&raw),
                bindings,
            })
        })();
        Box::pin(async move { result })
    }

    fn put_hotkeys(
        &self,
        bindings: BTreeMap<String, Vec<String>>,
    ) -> BoxFuture<'_, Result<HotkeysDto, ClientError>> {
        let result = (|| -> Result<HotkeysDto, ClientError> {
            let _g = self.lock.write().unwrap_or_else(|e| e.into_inner());
            let serialized = serde_json::to_vec_pretty(&bindings)?;
            self.write_atomic(&self.hotkeys_path(), &serialized)?;
            Ok(HotkeysDto {
                revision: sha256_revision(&serialized),
                bindings,
            })
        })();
        Box::pin(async move { result })
    }

    fn get_home_note(&self) -> BoxFuture<'_, Result<HomeNoteDto, ClientError>> {
        let result = (|| -> Result<HomeNoteDto, ClientError> {
            let _g = self.lock.read().unwrap_or_else(|e| e.into_inner());
            let raw = Self::read_bytes_or_empty(&self.home_note_path())?;
            if raw.is_empty() {
                return Ok(HomeNoteDto {
                    revision: sha256_revision(b"null"),
                    target: None,
                });
            }
            let target: Option<HomeNoteTargetDto> = serde_json::from_slice(&raw)?;
            Ok(HomeNoteDto {
                revision: sha256_revision(&raw),
                target,
            })
        })();
        Box::pin(async move { result })
    }

    fn put_home_note(
        &self,
        target: Option<HomeNoteTargetDto>,
    ) -> BoxFuture<'_, Result<HomeNoteDto, ClientError>> {
        let result = (|| -> Result<HomeNoteDto, ClientError> {
            let _g = self.lock.write().unwrap_or_else(|e| e.into_inner());
            let serialized = serde_json::to_vec_pretty(&target)?;
            self.write_atomic(&self.home_note_path(), &serialized)?;
            Ok(HomeNoteDto {
                revision: sha256_revision(&serialized),
                target,
            })
        })();
        Box::pin(async move { result })
    }

    fn get_frecency(
        &self,
        limit: Option<usize>,
    ) -> BoxFuture<'_, Result<FrecencyDto, ClientError>> {
        let result = (|| -> Result<FrecencyDto, ClientError> {
            let _g = self.lock.read().unwrap_or_else(|e| e.into_inner());
            let raw = Self::read_bytes_or_empty(&self.frecency_path())?;
            let stored: StoredFrecency = if raw.is_empty() {
                StoredFrecency::default()
            } else {
                serde_json::from_slice(&raw)?
            };
            let now = chrono::Utc::now().timestamp();
            let mut entries = Vec::new();
            for (key, rec) in stored.entries {
                if let Some((vid, path_str)) = key.split_once('\t')
                    && let Ok(vp) = VaultPath::new(path_str)
                {
                    let score = frecency_score(rec.count, rec.last_opened_epoch, now);
                    entries.push(FrecencyEntryDto {
                        vault_id: VaultId::new(vid),
                        path: vp,
                        count: rec.count,
                        last_opened_epoch: rec.last_opened_epoch,
                        score,
                    });
                }
            }
            entries.sort_by(|a, b| {
                b.score
                    .total_cmp(&a.score)
                    .then_with(|| b.last_opened_epoch.cmp(&a.last_opened_epoch))
            });
            if let Some(lim) = limit {
                entries.truncate(lim);
            }
            Ok(FrecencyDto { entries })
        })();
        Box::pin(async move { result })
    }

    fn record_open(&self, req: FrecencyRecordRequest) -> BoxFuture<'_, Result<(), ClientError>> {
        let result = (|| -> Result<(), ClientError> {
            let _g = self.lock.write().unwrap_or_else(|e| e.into_inner());
            let raw = Self::read_bytes_or_empty(&self.frecency_path())?;
            let mut stored: StoredFrecency = if raw.is_empty() {
                StoredFrecency::default()
            } else {
                serde_json::from_slice(&raw)?
            };
            let now = chrono::Utc::now().timestamp();
            for item in req.opens {
                let key = format!("{}\t{}", item.vault_id.as_str(), item.path.as_str());
                let rec = stored.entries.entry(key).or_default();
                rec.count = rec.count.saturating_add(1);
                rec.last_opened_epoch = item.opened_at_epoch.unwrap_or(now);
            }
            let serialized = serde_json::to_vec_pretty(&stored)?;
            self.write_atomic(&self.frecency_path(), &serialized)?;
            Ok(())
        })();
        Box::pin(async move { result })
    }

    fn get_drawing_library(&self) -> BoxFuture<'_, Result<DrawingLibraryDto, ClientError>> {
        let result = (|| -> Result<DrawingLibraryDto, ClientError> {
            let _g = self.lock.read().unwrap_or_else(|e| e.into_inner());
            let raw = Self::read_bytes_or_empty(&self.drawing_library_path())?;
            if raw.is_empty() {
                let empty = serde_json::json!({
                    "type": "excalidrawlib",
                    "version": 2,
                    "libraryItems": []
                });
                let bytes = serde_json::to_vec(&empty)?;
                return Ok(DrawingLibraryDto {
                    revision: sha256_revision(&bytes),
                    library_type: "excalidrawlib".into(),
                    version: 2,
                    library_items: Vec::new(),
                });
            }
            let val: serde_json::Value = serde_json::from_slice(&raw)?;
            let library_type = val
                .get("type")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("excalidrawlib")
                .to_owned();
            let version = val
                .get("version")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(2) as u32;
            let library_items = val
                .get("libraryItems")
                .or_else(|| val.get("library_items"))
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default();
            Ok(DrawingLibraryDto {
                revision: sha256_revision(&raw),
                library_type,
                version,
                library_items,
            })
        })();
        Box::pin(async move { result })
    }

    fn put_drawing_library(
        &self,
        library: DrawingLibraryDto,
    ) -> BoxFuture<'_, Result<DrawingLibraryDto, ClientError>> {
        let result = (|| -> Result<DrawingLibraryDto, ClientError> {
            let _g = self.lock.write().unwrap_or_else(|e| e.into_inner());
            let payload = serde_json::json!({
                "type": library.library_type,
                "version": library.version,
                "libraryItems": library.library_items,
            });
            let serialized = serde_json::to_vec_pretty(&payload)?;
            self.write_atomic(&self.drawing_library_path(), &serialized)?;
            Ok(DrawingLibraryDto {
                revision: sha256_revision(&serialized),
                library_type: library.library_type,
                version: library.version,
                library_items: library.library_items,
            })
        })();
        Box::pin(async move { result })
    }
}
