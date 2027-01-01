//! Remote server, account, admin, and collaborative editing integration on `NotesApp`.
//!
//! Hard invariant: Mode 1 Local Embedded runs with ZERO Tokio runtime initialization,
//! ZERO workspace banners, ZERO admin surfaces, and ZERO per-frame overhead.

use super::*;
use crate::client_bridge::{BridgeCommand, BridgeEvent, ServerStatus};
use eframe::egui::Widget;
use rustidian_protocol::{
    AuthMode, CollabEvent, CollabMode, CollabSyncState, MutationId, OAuthScope, ServerEvent,
    ServerId, VaultId, VaultPath,
};

impl NotesApp {
    /// Non-blocking drain of `ClientBridge` & live `CollabDocHandle` events inside `NotesApp::logic()`.
    pub(super) fn poll_client_bridge(&mut self, ctx: &egui::Context) {
        let should_attach_ctx = !self.client_repaint_set
            && (!self.client_bridge.server_entries().is_empty()
                || self.client_bridge.is_remote_active()
                || self.vault_manager.open
                || self.dialog == Some(Dialog::Settings));
        if should_attach_ctx {
            self.client_bridge.set_repaint_ctx(ctx.clone());
            self.client_repaint_set = true;
        }

        while let Some(event) = self.client_bridge.try_recv() {
            self.vault_manager
                .handle_event(&event, &mut self.client_bridge);
            self.account_ui.handle_event(&event);
            self.admin_ui.handle_event(&event);
            self.handle_bridge_event(ctx, event);
        }

        if self.client_bridge.is_remote_active() {
            let collab_events = self.client_bridge.poll_collab_events();
            for (path, event) in collab_events {
                self.handle_collab_event(ctx, &path, event);
            }
            // Update probe metrics for remote SSE & offline pending tabs.
            let pending_dirty = self.count_remote_offline_pending_tabs();
            self.client_bridge.set_offline_pending_tabs(pending_dirty);
            crate::ui_probe::metric(
                ctx,
                "remote-sse-connected",
                if self.client_bridge.remote_sse_connected() {
                    1.0
                } else {
                    0.0
                },
            );
            crate::ui_probe::metric(
                ctx,
                "remote-offline-pending-tabs",
                self.client_bridge.remote_offline_pending_tabs() as f32,
            );
        }
    }

    fn count_remote_offline_pending_tabs(&self) -> usize {
        if self.client_bridge.remote_sse_connected() {
            return 0;
        }
        self.tabs
            .iter()
            .filter(|tab| !tab.document.is_blank() && tab.document.dirty())
            .count()
    }

    fn handle_bridge_event(&mut self, ctx: &egui::Context, event: BridgeEvent) {
        match event {
            BridgeEvent::RemoteVaultOpened { result, .. } => match result {
                Ok(identity) => {
                    self.status = format!("Connected to {}", identity.name);
                    self.error = None;
                    self.collab_ui.clear();
                    self.remote_note_revisions.clear();
                    self.remote_saving_paths.clear();
                }
                Err(err) => {
                    self.error = Some(format!("Could not open remote vault: {err}"));
                }
            },
            BridgeEvent::RemoteVaultSyncUpdate { update, .. } => match update {
                Ok(rustidian_client::SyncUpdate::Phase1(snapshot))
                | Ok(rustidian_client::SyncUpdate::Complete(snapshot)) => {
                    self.install_remote_snapshot(&snapshot);
                }
                Ok(rustidian_client::SyncUpdate::Progress { .. }) => {}
                Err(err) => {
                    self.error = Some(format!("Remote sync error: {err}"));
                }
            },
            BridgeEvent::RemoteNoteRead { path, result, .. } => {
                let rel = PathBuf::from(path.as_str());
                match result {
                    Ok(doc) => {
                        self.remote_note_revisions
                            .insert(rel.clone(), doc.revision.clone());
                        if let Some(vault) = self.vault.as_mut() {
                            vault.apply_remote_note(rel.clone(), doc.content.clone());
                        }
                        for tab in &mut self.tabs {
                            if tab.document.path == rel && !tab.document.dirty() {
                                tab.replace(Document::provisional(
                                    rel.clone(),
                                    doc.content.clone(),
                                ));
                            }
                        }
                    }
                    Err(err) => {
                        self.error = Some(format!("Could not read remote note: {err}"));
                    }
                }
            }
            BridgeEvent::RemoteNoteSaved { path, result, .. } => {
                let rel = PathBuf::from(path.as_str());
                self.remote_saving_paths.remove(&rel);
                match result {
                    Ok(saved) => {
                        self.remote_note_revisions
                            .insert(rel.clone(), saved.revision.clone());
                        if let Some(vault) = self.vault.as_mut() {
                            for tab in &mut self.tabs {
                                if tab.document.path == rel {
                                    let text = tab.document.text.clone();
                                    vault.commit_save(&mut tab.document, text);
                                    tab.edited_at = None;
                                }
                            }
                        }
                    }
                    Err(err) => {
                        if err.is_unauthorized {
                            let pending = self.count_remote_offline_pending_tabs().max(1);
                            if let Some(active) = self.client_bridge.active_remote_mut() {
                                active.connection_banner = Some(
                                    crate::client_bridge::ConnectionBannerState {
                                        message: "Session expired — sign in again to resume sync. Your unsaved edits are kept safely locally.".into(),
                                        auth_required: true,
                                        pending_edits: pending,
                                    },
                                );
                            }
                        } else {
                            self.error = Some(format!("Remote save failed: {err}"));
                        }
                    }
                }
            }
            BridgeEvent::VaultSettingsLoaded { result, .. }
            | BridgeEvent::VaultSettingsUpdated { result, .. } => {
                self.collab_ui.vault_settings_saving = false;
                match result {
                    Ok(dto) => {
                        self.collab_ui.vault_settings_draft = Some(dto.collab);
                        self.collab_ui.vault_settings_error = None;
                    }
                    Err(err) => {
                        self.collab_ui.vault_settings_error = Some(err.message);
                    }
                }
            }
            BridgeEvent::CollabDocOpened { path, result, .. } => {
                let rel = PathBuf::from(path.as_str());
                match result {
                    Ok(mode) => {
                        if let Some(handle) = self.client_bridge.active_collab_handle(&path) {
                            let text = handle.current_text();
                            for tab in &mut self.tabs {
                                if tab.document.path == rel && !tab.document.dirty() {
                                    tab.replace(Document::provisional(rel.clone(), text.clone()));
                                }
                            }
                        }
                        if mode == CollabMode::Read {
                            self.status = "Collaborative note opened (read-only)".into();
                        }
                    }
                    Err(err) => {
                        self.error = Some(format!("Collaborative session unavailable: {err}"));
                    }
                }
            }
            BridgeEvent::CollabDocFlushed { result, .. } => match result {
                Ok(_) => self.status = "Flushed collaborative note to disk".into(),
                Err(err) => self.error = Some(format!("Flush failed: {err}")),
            },
            BridgeEvent::LockReleased { result, .. } => match result {
                Ok(()) => self.status = "Advisory lock released".into(),
                Err(err) => self.error = Some(format!("Could not release lock: {err}")),
            },
            BridgeEvent::RemoteVaultSseState {
                connected: true, ..
            } if !self.client_bridge.has_realtime_collab() => {
                // Replay any dirty non-collab remote tabs automatically on reconnect.
                let dirty_indices: Vec<usize> = self
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| !t.document.is_blank() && t.document.dirty())
                    .map(|(i, _)| i)
                    .collect();
                for idx in dirty_indices {
                    self.save_remote_tab(idx, false);
                }
            }
            BridgeEvent::RemoteVaultEvent { envelope, .. } => match &envelope.event {
                ServerEvent::NoteUpserted { path, .. } => {
                    let rel = PathBuf::from(path.as_str());
                    let has_collab = self.client_bridge.active_collab_handle(path).is_some();
                    let is_open_clean = self
                        .tabs
                        .iter()
                        .any(|t| t.document.path == rel && !t.document.dirty());
                    if is_open_clean && !has_collab {
                        self.client_bridge
                            .send(BridgeCommand::ReadRemoteNote { path: path.clone() });
                    }
                }
                ServerEvent::NoteDeleted { path, .. } => {
                    let rel = PathBuf::from(path.as_str());
                    if let Some(vault) = self.vault.as_mut() {
                        vault.notes.retain(|n| n.path != rel);
                        self.tree = Tree::from_vault(vault);
                        self.files = rustidian::search::FileMatcher::from_vault(vault);
                    }
                }
                ServerEvent::CollabPresenceChanged { path, participants } => {
                    // Follow Mode cross-tab tracking: if the followed peer moved to another note, open it!
                    if let Some(target) = self.collab_ui.following.clone()
                        && participants
                            .iter()
                            .any(|p| p.session_id == target.session_id)
                    {
                        let target_rel = PathBuf::from(path.as_str());
                        if self
                            .tabs
                            .get(self.active)
                            .is_none_or(|t| t.document.path != target_rel)
                        {
                            self.open_note(&target_rel);
                        }
                    }
                }
                _ => {}
            },
            BridgeEvent::AuthSignedOut { .. } => {
                self.collab_ui.clear();
                self.remote_note_revisions.clear();
                self.remote_saving_paths.clear();
                self.status = "Signed out".into();
                ctx.request_repaint();
            }
            _ => {}
        }
    }

    fn handle_collab_event(&mut self, ctx: &egui::Context, path: &VaultPath, event: CollabEvent) {
        let rel = PathBuf::from(path.as_str());
        match event {
            CollabEvent::TextChanged {
                new_text,
                adjusted_selection,
                ..
            } => {
                if let Some(vault) = self.vault.as_mut() {
                    vault.apply_remote_note(rel.clone(), new_text.clone());
                }
                for tab in &mut self.tabs {
                    if tab.document.path == rel {
                        tab.document.text.clone_from(&new_text);
                        if let Some((anchor, head)) = adjusted_selection {
                            let id = egui::Id::unique(("note-editor", tab.id(), tab.editor_path()));
                            if let Some(mut state) =
                                egui::widgets::text_edit::TextEditState::load(ctx, id)
                            {
                                state
                                    .cursor
                                    .set_char_range(Some(egui::text::CCursorRange::two(
                                        egui::text::CCursor::new(anchor),
                                        egui::text::CCursor::new(head),
                                    )));
                                state.store(ctx, id);
                            }
                        }
                    }
                }
                ctx.request_repaint();
            }
            CollabEvent::Materialized { revision } => {
                self.remote_note_revisions.insert(rel.clone(), revision);
                if let Some(vault) = self.vault.as_mut() {
                    for tab in &mut self.tabs {
                        if tab.document.path == rel {
                            let text = tab.document.text.clone();
                            vault.commit_save(&mut tab.document, text);
                            tab.edited_at = None;
                        }
                    }
                }
            }
            CollabEvent::Relocated {
                old_path, new_path, ..
            } => {
                let from = PathBuf::from(old_path.as_str());
                let to = PathBuf::from(new_path.as_str());
                for tab in &mut self.tabs {
                    if tab.document.path == from {
                        tab.document.path = to.clone();
                    }
                }
            }
            CollabEvent::Error(problem) => {
                self.error = Some(problem.detail.unwrap_or(problem.title));
            }
            _ => {}
        }
    }

    fn install_remote_snapshot(&mut self, snapshot: &rustidian::snapshot::VaultSnapshot) {
        let vault = Vault::from_snapshot(snapshot);
        let first_note = vault
            .notes
            .iter()
            .find(|n| n.path.as_path() == Path::new("Home.md"))
            .or_else(|| vault.notes.first())
            .map(|n| n.path.clone());
        self.tree = Tree::from_vault(&vault);
        self.files = rustidian::search::FileMatcher::from_vault(&vault);
        self.search_cache.invalidate();
        self.graph.invalidate();
        self.vault = Some(vault);

        if self.tabs.is_empty()
            && let Some(path) = first_note
        {
            self.open_remote_note(&path, false);
        }
        self.ctx.request_repaint();
    }

    pub(super) fn open_remote_vault(&mut self, server_id: ServerId, vault_id: VaultId) {
        // Stop local file watcher and clear local vault state cleanly.
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.watcher = None;
            self.watch_events = None;
            self.watcher_root = None;
        }
        self.loading = None;
        self.loading_root = None;
        self.vault_listed = false;
        self.tabs.clear();
        self.closed_tabs.clear();
        self.active = 0;
        self.collab_ui.clear();
        self.remote_note_revisions.clear();
        self.remote_saving_paths.clear();
        self.status = "Connecting to remote vault…".into();
        self.client_bridge.send(BridgeCommand::OpenRemoteVault {
            server_id,
            vault_id,
        });
        self.ctx.request_repaint();
    }

    pub(super) fn close_remote_vault_if_active(&mut self) {
        if self.client_bridge.is_remote_active() {
            self.client_bridge.send(BridgeCommand::CloseRemoteVault);
            self.collab_ui.clear();
            self.remote_note_revisions.clear();
            self.remote_saving_paths.clear();
        }
    }

    pub(super) fn sign_out_server(&mut self, server_id: ServerId) {
        // Best-effort save dirty tabs on that server before revoking credentials.
        if self
            .client_bridge
            .active_remote()
            .is_some_and(|a| a.server_id == server_id)
        {
            for idx in 0..self.tabs.len() {
                if self.tabs[idx].document.dirty() {
                    self.save_remote_tab(idx, true);
                }
            }
        }
        self.account_ui.reset();
        self.admin_ui.reset();
        self.collab_ui.clear();
        self.client_bridge
            .send(BridgeCommand::SignOut { server_id });
    }

    /// Opens a note when a remote vault is active. Returns `true` if handled remotely.
    pub(super) fn open_remote_note(&mut self, path: &Path, new_tab: bool) -> bool {
        let Some(active) = self.client_bridge.active_remote() else {
            return false;
        };
        let can_write = active.identity.capabilities.can_write;
        let realtime = self.client_bridge.has_realtime_collab();
        let cached_text = self
            .vault
            .as_ref()
            .and_then(|v| v.indexed_text(path))
            .map(str::to_owned)
            .unwrap_or_default();
        let document = Document::provisional(path.to_owned(), cached_text);
        if new_tab || self.tabs.is_empty() {
            let mut tab = Tab::new(document);
            self.editor_preferences.apply(&mut tab);
            if !can_write {
                tab.set_view(View::Read);
            }
            self.tabs.push(tab);
            self.active = self.tabs.len() - 1;
        } else if let Err(err) = self.tabs[self.active].open(document) {
            self.error = Some(err.into());
        } else if !can_write {
            self.tabs[self.active].set_view(View::Read);
        }
        self.cache = CommonMarkCache::default();
        self.find = Default::default();
        self.focus_editor();

        if let Some(vp) = rustidian::snapshot::path_to_vault_path(path) {
            self.client_bridge
                .send(BridgeCommand::ReadRemoteNote { path: vp.clone() });
            if realtime && rustidian::vault::is_markdown(path) {
                self.client_bridge.send(BridgeCommand::OpenCollabDoc {
                    path: vp,
                    write: can_write,
                });
            }
        }
        true
    }

    /// Saves or flushes a tab when a remote vault is active. Returns `true` if handled remotely.
    pub(super) fn save_remote_tab(&mut self, index: usize, force_flush: bool) -> bool {
        if !self.client_bridge.is_remote_active() {
            return false;
        }
        let Some(tab) = self.tabs.get(index) else {
            return true;
        };
        if tab.document.is_blank() || tab.document.is_image() {
            return true;
        }
        let Some(vp) = rustidian::snapshot::path_to_vault_path(&tab.document.path) else {
            return true;
        };
        if self.client_bridge.active_collab_handle(&vp).is_some() {
            if force_flush {
                self.client_bridge.send(BridgeCommand::FlushCollabDoc {
                    path: vp,
                    capture_recovery: false,
                });
            }
            return true;
        }
        if !tab.document.dirty() && !force_flush {
            return true;
        }
        if self.remote_saving_paths.contains(&tab.document.path) {
            return true;
        }
        self.remote_saving_paths.insert(tab.document.path.clone());
        let expected_revision = self.remote_note_revisions.get(&tab.document.path).cloned();
        let text = tab.document.text.clone();
        self.client_bridge.send(BridgeCommand::SaveRemoteNote {
            path: vp,
            text,
            expected_revision,
            mutation_id: Some(MutationId::new(format!(
                "mut-{}",
                chrono::Utc::now().timestamp_millis()
            ))),
        });
        true
    }

    pub(super) fn close_remote_tab_collab(&mut self, closed_path: &Path) {
        if !self.client_bridge.is_remote_active() {
            return;
        }
        if self.tabs.iter().any(|t| t.document.path == closed_path) {
            return;
        }
        if let Some(vp) = rustidian::snapshot::path_to_vault_path(closed_path)
            && self.client_bridge.active_collab_handle(&vp).is_some()
        {
            self.client_bridge
                .send(BridgeCommand::CloseCollabDoc { path: vp });
        }
    }

    /// Slim non-blocking workspace banners docked above editor content.
    /// NEVER shown in Mode 1 Local Embedded!
    pub(super) fn show_workspace_banners(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let Some(active) = self.client_bridge.active_remote() else {
            return;
        };
        let server_id = active.server_id.clone();
        let conn_banner = active.connection_banner.clone();
        let perm_banner = active.permission_banner.clone();
        let can_force_unlock = active.identity.capabilities.can_admin;

        let active_vp = self
            .tabs
            .get(self.active)
            .and_then(|t| rustidian::snapshot::path_to_vault_path(&t.document.path));
        let collab_offline_pending = active_vp.as_ref().and_then(|vp| {
            self.client_bridge
                .active_collab_handle(vp)
                .and_then(|h| match h.sync_state() {
                    CollabSyncState::Offline { pending_updates } if pending_updates > 0 => {
                        Some(pending_updates)
                    }
                    _ => None,
                })
        });
        let active_lock = active_vp
            .as_ref()
            .and_then(|vp| active.active_locks.get(vp).cloned());

        // 1. Connection / Offline / Auth-required banner
        if let Some(banner) = conn_banner {
            let mut retry_clicked = false;
            let mut signin_clicked = false;
            let mut dismiss_clicked = false;
            let frame = egui::Frame::new()
                .fill(ui.visuals().faint_bg_color)
                .stroke(Stroke::new(
                    theme::space::HAIRLINE,
                    ui.visuals().widgets.noninteractive.bg_stroke.color,
                ))
                .inner_margin(theme::space::margin(theme::space::M, theme::space::XS))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        theme::icon_image(Icon::CalloutWarning, ui.visuals().warn_fg_color)
                            .fit_to_exact_size(egui::Vec2::splat(theme::space::ICON_SM))
                            .ui(ui);
                        ui.label(RichText::new(&banner.message).size(13.0));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if banner.auth_required && ui.small_button("Dismiss").clicked() {
                                dismiss_clicked = true;
                            }
                            let label = if banner.auth_required {
                                "Sign in…"
                            } else {
                                "Retry now"
                            };
                            let action_btn = ui.small_button(label);
                            crate::ui_probe::record(
                                ctx,
                                "workspace-connection-action",
                                action_btn.rect,
                            );
                            if action_btn.clicked() {
                                if banner.auth_required {
                                    signin_clicked = true;
                                } else {
                                    retry_clicked = true;
                                }
                            }
                        });
                    });
                });
            crate::ui_probe::record(ctx, "workspace-connection-banner", frame.response.rect);
            if retry_clicked {
                self.client_bridge.send(BridgeCommand::RefreshServer {
                    server_id: server_id.clone(),
                });
            }
            if signin_clicked {
                self.vault_manager.start_sign_in(
                    self.vault.as_ref().map(|v| v.root.as_path()),
                    server_id.clone(),
                    &mut self.client_bridge,
                );
            }
            if dismiss_clicked {
                self.client_bridge.dismiss_connection_banner();
            }
        }

        // 2. Mid-session permission_changed / permission_revoked banner
        if let Some(banner) = perm_banner {
            let mut copy_draft = false;
            let mut signin = false;
            let mut dismiss = false;
            let frame = egui::Frame::new()
                .fill(ui.visuals().faint_bg_color)
                .stroke(Stroke::new(
                    theme::space::HAIRLINE,
                    ui.visuals().widgets.noninteractive.bg_stroke.color,
                ))
                .inner_margin(theme::space::margin(theme::space::M, theme::space::XS))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        theme::icon_image(Icon::CalloutWarning, ui.visuals().warn_fg_color)
                            .fit_to_exact_size(egui::Vec2::splat(theme::space::ICON_SM))
                            .ui(ui);
                        ui.label(RichText::new(&banner.message).size(13.0));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("Dismiss").clicked() {
                                dismiss = true;
                            }
                            if banner.requires_signin && ui.small_button("Sign in…").clicked() {
                                signin = true;
                            }
                            if ui.small_button("Copy draft").clicked() {
                                copy_draft = true;
                            }
                        });
                    });
                });
            crate::ui_probe::record(ctx, "workspace-permission-banner", frame.response.rect);
            if copy_draft && let Some(tab) = self.tabs.get(self.active) {
                ctx.copy_text(tab.document.text.clone());
                self.status = "Draft copied to clipboard".into();
            }
            if signin {
                self.vault_manager.start_sign_in(
                    self.vault.as_ref().map(|v| v.root.as_path()),
                    server_id.clone(),
                    &mut self.client_bridge,
                );
            }
            if dismiss {
                self.client_bridge.dismiss_permission_banner();
            }
        }

        // 3. Collaborative offline WAL banner
        if let Some(pending) = collab_offline_pending
            && crate::collab_ui::show_offline_banner(ui, pending)
        {
            self.client_bridge.send(BridgeCommand::RefreshServer {
                server_id: server_id.clone(),
            });
        }

        // 4. Advisory lock banner (with admin force-unlock confirmation modal)
        if let Some(lock) = active_lock
            && let Some(confirmed) = crate::collab_ui::show_lock_banner(
                ui,
                ctx,
                &mut self.collab_ui,
                &lock,
                can_force_unlock,
            )
        {
            self.client_bridge.send(BridgeCommand::ReleaseLock {
                path: confirmed.path,
                lock_id: Some(confirmed.lock_id),
                force: true,
            });
        }
    }

    /// Right-aligned collaborator avatar stack & agent badge in the editor header bar.
    pub(super) fn show_editor_header_collab(&mut self, ui: &mut egui::Ui) {
        if !self.client_bridge.has_realtime_collab() {
            return;
        }
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let Some(vp) = rustidian::snapshot::path_to_vault_path(&tab.document.path) else {
            return;
        };
        let cursors = self
            .client_bridge
            .active_collab_handle(&vp)
            .map(|h| h.remote_cursors())
            .unwrap_or_default();
        let (presence, show_agent_presence) = self
            .client_bridge
            .active_remote()
            .map(|a| {
                let p = a.vault_presence.get(&vp).cloned().unwrap_or_default();
                let show_agent = a
                    .collab_settings
                    .as_ref()
                    .is_none_or(|s| s.show_agent_presence);
                (p, show_agent)
            })
            .unwrap_or_default();
        crate::collab_ui::show_header_avatars(
            ui,
            &mut self.collab_ui,
            &cursors,
            &presence,
            show_agent_presence,
        );
    }

    /// Status bar collab sync chip / read-only indicator. Zero overhead in Mode 1.
    pub(super) fn show_status_bar_remote(&mut self, ui: &mut egui::Ui) {
        let Some(active) = self.client_bridge.active_remote() else {
            return;
        };
        let can_write = active.identity.capabilities.can_write;
        let realtime = self.client_bridge.has_realtime_collab();
        if realtime {
            let active_vp = self
                .tabs
                .get(self.active)
                .and_then(|t| rustidian::snapshot::path_to_vault_path(&t.document.path));
            let (sync_state, editors) = match active_vp.as_ref() {
                Some(vp) => {
                    let st = self.client_bridge.active_collab_handle(vp).map_or(
                        if !can_write {
                            CollabSyncState::ReadOnly
                        } else if self.client_bridge.remote_sse_connected() {
                            CollabSyncState::Synced
                        } else {
                            CollabSyncState::Connecting
                        },
                        |h| h.sync_state(),
                    );
                    (st, self.client_bridge.active_collab_editors(vp))
                }
                None => (CollabSyncState::Synced, 0),
            };
            let pending = self.client_bridge.pending_wal_updates();
            if crate::collab_ui::show_status_bar_chip(
                ui,
                &mut self.collab_ui,
                sync_state,
                editors,
                pending,
            ) {
                self.settings_page = settings_ui::Page::Account;
                self.ask(Dialog::Settings);
            }
        } else if !can_write {
            let label = ui.label(RichText::new("Read-only").size(11.0).weak());
            crate::ui_probe::record(ui.ctx(), "collab-status:readonly", label.rect);
        }
    }

    /// Availability predicates for the 10 Server / Account / Admin / Collab commands
    /// per `USER_MANAGEMENT_UI.md` §5.3. Returns `None` for non-remote commands.
    pub(super) fn remote_command_available(&self, command: &str) -> Option<bool> {
        let active_path = self
            .tabs
            .get(self.active)
            .map(|t| t.document.path.as_path());
        remote_command_available_for(&self.client_bridge, &self.collab_ui, active_path, command)
    }

    /// Executes one of the 10 Server / Account / Admin / Collab commands.
    pub(super) fn run_remote_command(&mut self, command: &str) -> bool {
        use rustidian::commands;
        match command {
            commands::SERVER_MANAGE => {
                self.manage_vaults();
                true
            }
            commands::SERVER_SIGN_IN => {
                let target = self
                    .client_bridge
                    .server_entries()
                    .values()
                    .find(|e| {
                        e.profile.auth_mode != Some(AuthMode::None)
                            && matches!(
                                e.status,
                                ServerStatus::SignedOut | ServerStatus::AuthRequired
                            )
                    })
                    .map(|e| e.profile.id.clone());
                if let Some(server_id) = target {
                    self.vault_manager.start_sign_in(
                        self.vault.as_ref().map(|v| v.root.as_path()),
                        server_id,
                        &mut self.client_bridge,
                    );
                } else {
                    self.manage_vaults();
                }
                true
            }
            commands::SERVER_SIGN_OUT => {
                if let Some(server_id) = self
                    .client_bridge
                    .active_remote()
                    .map(|a| a.server_id.clone())
                {
                    self.sign_out_server(server_id);
                }
                true
            }
            commands::ACCOUNT_SETTINGS => {
                self.account_ui.set_target_server(
                    self.client_bridge
                        .active_remote()
                        .map(|a| a.server_id.clone()),
                );
                self.settings_page = settings_ui::Page::Account;
                self.ask(Dialog::Settings);
                true
            }
            commands::ADMIN_USERS => {
                if self.client_bridge.can_admin() {
                    self.settings_page = settings_ui::Page::Users;
                    self.ask(Dialog::Settings);
                }
                true
            }
            commands::ADMIN_COLLAB_SESSIONS => {
                if self.client_bridge.can_admin() {
                    self.admin_ui.active_tab = crate::admin_ui::AdminTab::Collab;
                    self.settings_page = settings_ui::Page::Users;
                    self.ask(Dialog::Settings);
                }
                true
            }
            commands::COLLAB_FOLLOW => {
                self.collab_ui.follow_picker_open = true;
                self.ctx.request_repaint();
                true
            }
            commands::COLLAB_STOP_FOLLOW => {
                self.collab_ui.stop_following();
                true
            }
            commands::COLLAB_FLUSH => {
                if let Some(tab) = self.tabs.get(self.active)
                    && let Some(vp) = rustidian::snapshot::path_to_vault_path(&tab.document.path)
                {
                    self.client_bridge.send(BridgeCommand::FlushCollabDoc {
                        path: vp,
                        capture_recovery: false,
                    });
                }
                true
            }
            commands::COLLAB_RELEASE_LOCK => {
                if let Some(active) = self.client_bridge.active_remote()
                    && let Some(tab) = self.tabs.get(self.active)
                    && let Some(vp) = rustidian::snapshot::path_to_vault_path(&tab.document.path)
                    && let Some(lock) = active.active_locks.get(&vp).cloned()
                {
                    let is_owner = self
                        .client_bridge
                        .server_entry(&active.server_id)
                        .and_then(|e| e.principal.as_ref())
                        .is_some_and(|p| p.user_id == lock.owner_user_id);
                    if is_owner {
                        self.client_bridge.send(BridgeCommand::ReleaseLock {
                            path: vp,
                            lock_id: Some(lock.lock_id),
                            force: false,
                        });
                    } else if active.identity.capabilities.can_admin {
                        self.collab_ui.force_unlock_confirm = Some(lock);
                    }
                }
                true
            }
            _ => false,
        }
    }
}

/// Pure availability predicate for the 10 Server / Account / Admin / Collab commands
/// (`USER_MANAGEMENT_UI.md` §5.3).
pub(crate) fn remote_command_available_for(
    bridge: &crate::client_bridge::ClientBridge,
    collab_ui: &crate::collab_ui::CollabUiState,
    active_path: Option<&Path>,
    command: &str,
) -> Option<bool> {
    use rustidian::commands;
    match command {
        commands::SERVER_MANAGE | commands::ACCOUNT_SETTINGS => Some(true),
        commands::SERVER_SIGN_IN => {
            let any_needs_signin = bridge.server_entries().values().any(|e| {
                e.profile.auth_mode != Some(AuthMode::None)
                    && matches!(
                        e.status,
                        ServerStatus::SignedOut | ServerStatus::AuthRequired
                    )
            });
            Some(any_needs_signin)
        }
        commands::SERVER_SIGN_OUT => {
            let signed_in = bridge.active_server_entry().is_some_and(|e| {
                e.profile.auth_mode != Some(AuthMode::None) && e.status == ServerStatus::Connected
            });
            Some(signed_in)
        }
        commands::ADMIN_USERS => Some(bridge.can_admin()),
        commands::ADMIN_COLLAB_SESSIONS => {
            let ok = bridge.can_admin()
                && bridge.active_remote().is_some_and(|a| {
                    bridge.server_supports_realtime_collab(&a.server_id)
                        && bridge.has_scope(&a.server_id, OAuthScope::AdminServer)
                });
            Some(ok)
        }
        commands::COLLAB_FOLLOW => {
            let ok = bridge.has_realtime_collab()
                && active_path
                    .and_then(rustidian::snapshot::path_to_vault_path)
                    .is_some_and(|vp| bridge.active_collab_editors(&vp) > 1);
            Some(ok)
        }
        commands::COLLAB_STOP_FOLLOW => {
            Some(bridge.has_realtime_collab() && collab_ui.is_following())
        }
        commands::COLLAB_FLUSH => {
            let ok = bridge.has_realtime_collab()
                && active_path
                    .and_then(rustidian::snapshot::path_to_vault_path)
                    .and_then(|vp| bridge.active_collab_handle(&vp))
                    .is_some_and(|h| h.mode() == CollabMode::Write);
            Some(ok)
        }
        commands::COLLAB_RELEASE_LOCK => {
            let ok = bridge.active_remote().is_some_and(|a| {
                a.identity.capabilities.advisory_locks
                    && active_path
                        .and_then(rustidian::snapshot::path_to_vault_path)
                        .and_then(|vp| a.active_locks.get(&vp))
                        .is_some_and(|lock| {
                            a.identity.capabilities.can_admin
                                || bridge
                                    .server_entry(&a.server_id)
                                    .and_then(|e| e.principal.as_ref())
                                    .is_some_and(|p| p.user_id == lock.owner_user_id)
                        })
            });
            Some(ok)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        account_ui::AccountUiState, admin_ui::AdminUiState, client_bridge::ClientBridge,
        collab_ui::CollabUiState, vault_manager::Manager,
    };
    use rustidian::commands;

    #[test]
    fn mode1_local_embedded_keeps_bridge_idle_and_gates_commands() {
        let tmp = tempfile::tempdir().unwrap();
        let bridge = ClientBridge::with_dirs(tmp.path().join("data"), tmp.path().join("state"));
        let collab_ui = CollabUiState::default();

        assert!(!bridge.runtime_initialized());
        assert!(!bridge.can_admin());
        assert!(!bridge.has_realtime_collab());
        assert!(!bridge.is_remote_active());
        assert_eq!(bridge.auth_mode(), AuthMode::None);

        // Always-available commands in Mode 1
        assert_eq!(
            remote_command_available_for(&bridge, &collab_ui, None, commands::SERVER_MANAGE),
            Some(true)
        );
        assert_eq!(
            remote_command_available_for(&bridge, &collab_ui, None, commands::ACCOUNT_SETTINGS),
            Some(true)
        );

        // Remote/admin/collab commands MUST be unavailable in Mode 1
        for unavailable in [
            commands::SERVER_SIGN_IN,
            commands::SERVER_SIGN_OUT,
            commands::ADMIN_USERS,
            commands::ADMIN_COLLAB_SESSIONS,
            commands::COLLAB_FOLLOW,
            commands::COLLAB_STOP_FOLLOW,
            commands::COLLAB_FLUSH,
            commands::COLLAB_RELEASE_LOCK,
        ] {
            assert_eq!(
                remote_command_available_for(&bridge, &collab_ui, None, unavailable),
                Some(false),
                "Mode 1 should gate off command: {unavailable}"
            );
        }

        // Non-remote commands return None
        assert_eq!(
            remote_command_available_for(&bridge, &collab_ui, None, "Open settings"),
            None
        );
    }

    #[test]
    fn headless_ui_surfaces_render_cleanly_in_mode1_without_initializing_tokio() {
        let tmp = tempfile::tempdir().unwrap();
        let mut bridge = ClientBridge::with_dirs(tmp.path().join("data"), tmp.path().join("state"));
        let mut account_ui = AccountUiState::default();
        let mut admin_ui = AdminUiState::default();
        let mut collab_ui = CollabUiState::default();
        let mut switcher = Manager::default();
        switcher.show_chooser(None);

        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::install_icons(&ctx);
        for dark in [false, true] {
            crate::theme::apply(&ctx, dark);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let ui_ctx = ui.ctx().clone();
                    let _ = account_ui.show(ui, &ui_ctx, &mut bridge);
                    admin_ui.show(ui, &ui_ctx, &mut bridge);
                    let mut settings = rustidian_protocol::VaultCollabSettings::default();
                    let _ = crate::collab_ui::show_vault_collab_settings(
                        ui,
                        &mut settings,
                        32,
                        false,
                        None,
                        true,
                    );
                    let _ = crate::collab_ui::show_status_bar_chip(
                        ui,
                        &mut collab_ui,
                        CollabSyncState::Synced,
                        2,
                        0,
                    );
                });
                let _ = switcher.show(ui.ctx(), None, false, &mut bridge);
            });
            out.textures_delta.clear();
        }
        // Pure local rendering + LoadRegistry must NEVER spin up Tokio!
        assert!(!bridge.runtime_initialized());
    }
}
