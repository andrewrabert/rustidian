//! Drawboard adapter. The canvas implementation is loaded from its package.
use super::{DocumentRender, DocumentRenderer, Plugin};
use crate::{
    plugin_protocol::{
        Frame, PluginHostRequest, PluginHostResponse, PluginVaultCapabilities, VERSION, VaultId,
    },
    plugin_surface::Surface,
};
use rustidian::vault::Document;
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
};

#[derive(Default)]
pub struct DrawingPlugin {
    input_blocked: bool,
    vault_context: Option<(VaultId, PluginVaultCapabilities)>,
    pending_host_requests: Vec<PluginHostRequest>,
    pending_host_responses: Vec<PluginHostResponse>,
    states: HashMap<(u64, PathBuf), (Surface, bool)>,
}

impl DrawingPlugin {
    #[allow(dead_code)]
    pub fn set_vault_context(&mut self, vault_id: VaultId, capabilities: PluginVaultCapabilities) {
        self.vault_context = Some((vault_id, capabilities));
    }

    #[allow(dead_code)]
    pub fn clear_vault_context(&mut self) {
        self.vault_context = None;
        self.pending_host_requests.clear();
        self.pending_host_responses.clear();
    }

    #[allow(dead_code)]
    pub fn drain_host_requests(&mut self) -> Vec<PluginHostRequest> {
        std::mem::take(&mut self.pending_host_requests)
    }

    #[allow(dead_code)]
    pub fn push_host_response(&mut self, response: PluginHostResponse) {
        self.pending_host_responses.push(response);
    }

    fn local_vault_id(vault_root: &Path) -> VaultId {
        let mut hasher = DefaultHasher::new();
        vault_root.hash(&mut hasher);
        VaultId::new(format!("local-{:016x}", hasher.finish()))
    }

    fn handle_local_host_request(
        vault_root: &Path,
        req: PluginHostRequest,
    ) -> Option<PluginHostResponse> {
        match req {
            PluginHostRequest::ExportToVault {
                request_id,
                suggested_folder,
                stem,
                extension,
                bytes,
            } => {
                let result = (|| -> Result<rustidian_protocol::VaultPath, String> {
                    if stem.contains(['/', '\\'])
                        || stem.is_empty()
                        || matches!(stem.as_str(), "." | "..")
                    {
                        return Err("Invalid export filename.".into());
                    }
                    let base_dir = if suggested_folder.is_root() {
                        vault_root.to_path_buf()
                    } else {
                        vault_root.join(suggested_folder.as_str())
                    };
                    #[cfg(target_arch = "wasm32")]
                    {
                        let _ = (&base_dir, &stem, &extension, &bytes);
                        Err("Local drawing export is not supported in the browser.".into())
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        std::fs::create_dir_all(&base_dir).map_err(|e| e.to_string())?;
                        let mut suffix = 0usize;
                        let target = loop {
                            let file_name = if suffix == 0 {
                                format!("{stem}.{extension}")
                            } else {
                                format!("{stem} {suffix}.{extension}")
                            };
                            let candidate = base_dir.join(&file_name);
                            if !candidate.exists() {
                                break candidate;
                            }
                            suffix += 1;
                        };
                        let mut tmp = tempfile::NamedTempFile::new_in(&base_dir)
                            .map_err(|e| e.to_string())?;
                        use std::io::Write;
                        tmp.write_all(&bytes).map_err(|e| e.to_string())?;
                        tmp.persist_noclobber(&target)
                            .map_err(|e| e.error.to_string())?;
                        let rel = target
                            .strip_prefix(vault_root)
                            .map_err(|e| e.to_string())?
                            .to_string_lossy()
                            .replace('\\', "/");
                        rustidian_protocol::VaultPath::new(rel).map_err(|e| e.to_string())
                    }
                })();
                Some(PluginHostResponse::Exported { request_id, result })
            }
            PluginHostRequest::ReadVaultAsset { request_id, path } => {
                let result =
                    std::fs::read(vault_root.join(path.as_str())).map_err(|e| e.to_string());
                Some(PluginHostResponse::AssetBytes { request_id, result })
            }
            PluginHostRequest::LoadDrawingLibrary { request_id } => {
                let result = rustidian::vaults::location()
                    .and_then(|p| p.parent().map(|d| d.join("drawing-library.excalidrawlib")))
                    .ok_or_else(|| "Cannot locate library storage.".to_owned())
                    .and_then(|p| match std::fs::read_to_string(&p) {
                        Ok(s) => Ok(Some(s)),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                        Err(e) => Err(e.to_string()),
                    });
                Some(PluginHostResponse::DrawingLibraryLoaded { request_id, result })
            }
            PluginHostRequest::SaveDrawingLibrary { request_id, json } => {
                let result = rustidian::vaults::location()
                    .and_then(|p| p.parent().map(|d| d.join("drawing-library.excalidrawlib")))
                    .ok_or_else(|| "Cannot locate library storage.".to_owned())
                    .and_then(|p| std::fs::write(&p, json).map_err(|e| e.to_string()));
                Some(PluginHostResponse::DrawingLibrarySaved { request_id, result })
            }
            PluginHostRequest::UpdateDrawingPointer { .. } => None,
            PluginHostRequest::PickLocalFile { request_id, .. } => {
                Some(PluginHostResponse::LocalFilePicked {
                    request_id,
                    result: Err("Host file picker RPC is unavailable for this request.".into()),
                })
            }
            PluginHostRequest::AcquireAdvisoryLock { request_id, .. } => {
                Some(PluginHostResponse::AdvisoryLockAcquired {
                    request_id,
                    result: Err("Advisory locks are not enabled on local vaults.".into()),
                })
            }
            PluginHostRequest::ReleaseAdvisoryLock { request_id, .. } => {
                Some(PluginHostResponse::AdvisoryLockReleased {
                    request_id,
                    result: Ok(()),
                })
            }
        }
    }
}
impl Plugin for DrawingPlugin {
    fn id(&self) -> &'static str {
        "drawing"
    }
    fn name(&self) -> &'static str {
        "Drawboard"
    }
    fn document_renderer(&mut self) -> Option<&mut dyn DocumentRenderer> {
        Some(self)
    }
    fn on_event(&mut self, event: &super::PluginEvent) {
        match event {
            super::PluginEvent::VaultClosed => {
                self.states.clear();
                self.pending_host_requests.clear();
                self.pending_host_responses.clear();
            }
            super::PluginEvent::FrameBegin { input_blocked } => self.input_blocked = *input_blocked,
        }
    }
}
impl DocumentRenderer for DrawingPlugin {
    fn render(
        &mut self,
        ui: &mut eframe::egui::Ui,
        key: &(u64, PathBuf),
        document: &mut Document,
        vault_root: &Path,
    ) -> DocumentRender {
        if !rustidian::excalidraw::is_drawing(&document.path, &document.text) {
            return DocumentRender::NotHandled;
        }
        let (surface, markdown) = self.states.entry(key.clone()).or_default();
        if *markdown {
            if ui.button("Drawing").clicked() {
                *markdown = false;
            }
            return DocumentRender::Fallthrough;
        }
        let executable = match crate::plugin_packages::executable("drawing") {
            Ok(path) => path,
            Err(error) => {
                ui.label(error);
                return DocumentRender::Fallthrough;
            }
        };
        let before = document.text.clone();
        let mut input = ui.input(|input| input.raw.clone());
        input.events = ui.input(|input| input.events.clone());
        input.screen_rect = Some(ui.available_rect_before_wrap());
        let (vault_id, capabilities, legacy_vault_path) =
            if let Some((ref id, ref caps)) = self.vault_context {
                (id.clone(), caps.clone(), PathBuf::new())
            } else {
                let local_picker_dir =
                    (!vault_root.as_os_str().is_empty()).then(|| vault_root.display().to_string());
                (
                    Self::local_vault_id(vault_root),
                    PluginVaultCapabilities {
                        can_write: true,
                        excalidraw_crdt: false,
                        advisory_locks: false,
                        local_picker_dir,
                    },
                    vault_root.to_owned(),
                )
            };
        let host_responses = std::mem::take(&mut self.pending_host_responses);
        let request = Frame {
            protocol: VERSION,
            sequence: 0,
            key: key.clone(),
            text: before.clone(),
            vault_id,
            capabilities,
            host_responses,
            vault: legacy_vault_path,
            input,
            style: crate::plugin_protocol::wire_style(ui.style()),
            button_outlines: Some(crate::theme::button_outlines(ui.ctx())),
            show_drawing: true,
            disabled: self.input_blocked || !ui.is_enabled(),
            context_only: false,
            selection: None,
            focus: false,
            font: None,
        };
        let is_remote = self.vault_context.is_some();
        match surface.frame(ui, &executable, request) {
            Ok((edit, fallthrough)) => {
                for host_req in surface.take_host_requests() {
                    if is_remote {
                        self.pending_host_requests.push(host_req);
                    } else if let Some(resp) = Self::handle_local_host_request(vault_root, host_req)
                    {
                        self.pending_host_responses.push(resp);
                    }
                }
                if !self.input_blocked && ui.is_enabled() && !fallthrough {
                    // The child consumes these for canvas zoom. Its input state
                    // is separate, so also reserve them here before egui's
                    // end-of-pass application zoom handles the same keys.
                    ui.input_mut(|input| {
                        for key in [
                            eframe::egui::Key::Num0,
                            eframe::egui::Key::Plus,
                            eframe::egui::Key::Equals,
                            eframe::egui::Key::Minus,
                        ] {
                            input.consume_key(eframe::egui::Modifiers::COMMAND, key);
                        }
                    });
                }
                *markdown = fallthrough;
                let changed = if let Some(text) = edit {
                    if document.text != before {
                        return DocumentRender::Handled { changed: false };
                    }
                    document.text = text;
                    document.text != before
                } else {
                    false
                };
                ui.allocate_space(ui.available_size());
                DocumentRender::Handled { changed }
            }
            Err(error) => {
                use crate::theme::{self, Icon, Kind, space};
                ui.vertical_centered(|ui| {
                    ui.add_space(((ui.available_height() - 190.0) * 0.4).max(0.0));
                    ui.add(
                        theme::icon_image(Icon::Edit, theme::accent(ui))
                            .fit_to_exact_size(eframe::egui::Vec2::splat(28.0)),
                    );
                    ui.add_space(space::M);
                    ui.heading("Drawboard stopped");
                    ui.add_space(space::XS);
                    ui.label("Your drawing is still in this note.");
                    ui.add_space(space::L);
                    let restart = theme::button(ui, "Restart Drawboard", Kind::Primary);
                    crate::ui_probe::record(ui.ctx(), "drawing-plugin-restart", restart.rect);
                    ui.add_space(space::XS);
                    let source = theme::button(ui, "Open as Markdown", Kind::Ghost);
                    crate::ui_probe::record(ui.ctx(), "drawing-plugin-source", source.rect);
                    if restart.clicked() || source.clicked() {
                        *surface = Surface::default();
                        *markdown = source.clicked();
                        ui.ctx().request_repaint();
                    }
                    let id = ui.make_persistent_id(("drawing-error-details", key));
                    let mut expanded = ui.data_mut(|d| d.get_temp::<bool>(id).unwrap_or_default());
                    let details = ui.link(if expanded {
                        "Hide technical details"
                    } else {
                        "Show technical details"
                    });
                    crate::ui_probe::record(ui.ctx(), "drawing-error-details", details.rect);
                    if details.clicked() {
                        expanded = !expanded;
                        ui.data_mut(|d| d.insert_temp(id, expanded));
                    }
                    if expanded {
                        let message = ui.label(error);
                        crate::ui_probe::record(ui.ctx(), "drawing-error-message", message.rect);
                    }
                });
                DocumentRender::Handled { changed: false }
            }
        }
    }
}
