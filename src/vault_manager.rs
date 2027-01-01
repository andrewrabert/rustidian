use crate::{
    account_ui::{auth_mode_label, role_badge, status_badge, zeroize_string},
    client_bridge::{BridgeCommand, BridgeEvent, ClientBridge, ServerProbeResult, ServerStatus},
    collab_ui, theme, ui_probe,
};
use chrono::Utc;
use eframe::egui::{self, Align, FontId, Layout, RichText, ScrollArea, TextEdit};
use rustidian::{
    native_picker::{Kind, Picker},
    vaults::{self, Vaults},
};
use rustidian_client::{SecretString, ServerProfile, validate_server_url};
use rustidian_protocol::{
    AuthMode, CreateVaultRequest, OAuthScope, ServerId, UpdateVaultRequest, VaultCollabSettings,
    VaultCollabSettingsPatch, VaultId, VaultPermission, VaultSettingsPatch, VaultSummary,
};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Default, PartialEq)]
enum Page {
    #[default]
    Home,
    Open,
    Create,
}

/// Action returned by the unified Server & Vault Switcher (`Surface 1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwitcherAction {
    Local(PathBuf),
    Remote {
        server_id: ServerId,
        vault_id: VaultId,
    },
    AccountSettings(ServerId),
}

/// Returns `true` when `raw` is a non-loopback `http://` URL that requires explicit
/// LAN opt-in (`server-add-insecure-optin`) before connecting or probing.
#[must_use]
pub fn url_requires_insecure_opt_in(raw: &str) -> bool {
    let trimmed = raw.trim();
    if !trimmed.starts_with("http://") {
        return false;
    }
    validate_server_url(trimmed, false, false).is_err()
        && validate_server_url(trimmed, true, false).is_ok()
}

/// Pure submit-enable check for the Add/Edit Remote Server modal.
#[must_use]
pub fn can_submit_server_url(raw: &str, allow_insecure_http: bool) -> bool {
    validate_server_url(raw, allow_insecure_http, false).is_ok()
}

#[derive(Default)]
struct AddServerModal {
    editing_id: Option<ServerId>,
    url: String,
    name: String,
    allow_insecure_http: bool,
    probing: bool,
    probed_url: Option<String>,
    probe_result: Option<Result<ServerProbeResult, String>>,
    pending_connect_after_save: bool,
    pending_pat_after_save: bool,
}

struct OAuthWaitModal {
    server_id: ServerId,
    server_name: String,
    server_url: String,
    auth_mode: AuthMode,
    authorize_url: Option<String>,
    error: Option<String>,
}

struct PatModal {
    server_id: ServerId,
    server_name: String,
    input: String,
    reveal: bool,
    submitting: bool,
    error: Option<String>,
}

struct RemoteVaultFormModal {
    server_id: ServerId,
    editing: Option<(VaultId, Option<String>)>, // (vault_id, etag)
    name: String,
    slug: String,
    subdir: String,
    default_permission: VaultPermission,
    pinned: bool,
    collab_supported: bool,
    collab_settings: Option<VaultCollabSettings>,
    collab_loading: bool,
    max_server_editors: u32,
    submitting: bool,
    error: Option<String>,
}

struct DeleteRemoteVaultModal {
    server_id: ServerId,
    vault_id: VaultId,
    vault_name: String,
    delete_files: bool,
    confirm_name: String,
    submitting: bool,
    error: Option<String>,
}

pub struct Manager {
    pub open: bool,
    list: Result<Vaults, String>,
    saved_default: Option<PathBuf>,
    env_default: Option<PathBuf>,
    page: Page,
    folder: String,
    name: String,
    error: Option<String>,
    picker: Picker,
    focus: bool,
    parent_enter_observed: bool,

    // --- Remote servers & modals ---
    registry_loaded: bool,
    collapsed_servers: BTreeSet<ServerId>,
    add_server: Option<AddServerModal>,
    oauth_wait: Option<OAuthWaitModal>,
    pat_modal: Option<PatModal>,
    vault_form: Option<RemoteVaultFormModal>,
    delete_vault: Option<DeleteRemoteVaultModal>,
    pending_open_vault: Option<(ServerId, VaultId)>,
}

impl Default for Manager {
    fn default() -> Self {
        Self {
            open: false,
            list: Vaults::open(),
            saved_default: vaults::saved_default_vault(),
            env_default: vaults::env_default_vault(),
            page: Page::Home,
            folder: String::new(),
            name: String::new(),
            error: None,
            picker: Picker::default(),
            focus: false,
            parent_enter_observed: false,
            registry_loaded: false,
            collapsed_servers: BTreeSet::new(),
            add_server: None,
            oauth_wait: None,
            pat_modal: None,
            vault_form: None,
            delete_vault: None,
            pending_open_vault: None,
        }
    }
}

impl Manager {
    pub fn refresh(&mut self) {
        self.list = Vaults::open();
        self.saved_default = vaults::saved_default_vault();
        self.env_default = vaults::env_default_vault();
    }

    pub fn show_chooser(&mut self, current: Option<&Path>) {
        self.refresh();
        self.open = true;
        self.page = Page::Home;
        self.folder = current
            .map(|root| root.display().to_string())
            .unwrap_or_default();
        self.name.clear();
        self.error = self.list.as_ref().err().cloned();
        self.parent_enter_observed = false;
    }

    /// Opens the switcher and pre-populates the Add Server dialog with `url`,
    /// immediately probing it when the URL is valid without insecure-HTTP opt-in.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub fn prefill_and_probe_server(&mut self, url: String, bridge: &mut ClientBridge) {
        let trimmed = url.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        self.open = true;
        self.page = Page::Home;
        let allow_insecure_http = url_requires_insecure_opt_in(&trimmed);
        let can_probe = can_submit_server_url(&trimmed, allow_insecure_http);
        self.add_server = Some(AddServerModal {
            editing_id: None,
            url: trimmed.clone(),
            name: String::new(),
            allow_insecure_http,
            probing: can_probe,
            probed_url: can_probe.then_some(trimmed.clone()),
            probe_result: None,
            pending_connect_after_save: false,
            pending_pat_after_save: false,
        });
        if can_probe {
            bridge.send(BridgeCommand::ProbeServer {
                url: trimmed,
                allow_insecure_http,
            });
        }
    }

    /// Opens the switcher directly into OAuth 2.1 PKCE sign-in for `server_id`.
    pub fn start_sign_in(
        &mut self,
        current: Option<&Path>,
        server_id: ServerId,
        bridge: &mut ClientBridge,
    ) {
        self.show_chooser(current);
        self.begin_oauth_flow(server_id, bridge);
    }

    fn begin_oauth_flow(&mut self, server_id: ServerId, bridge: &mut ClientBridge) {
        let (server_name, server_url, auth_mode) = bridge
            .server_entry(&server_id)
            .map(|e| {
                (
                    e.profile.name.clone(),
                    e.profile.url.clone(),
                    e.capabilities
                        .as_ref()
                        .map(|c| c.auth_mode)
                        .or(e.profile.auth_mode)
                        .unwrap_or(AuthMode::OAuth2Embedded),
                )
            })
            .unwrap_or_else(|| {
                (
                    server_id.as_str().to_owned(),
                    String::new(),
                    AuthMode::OAuth2Embedded,
                )
            });
        self.oauth_wait = Some(OAuthWaitModal {
            server_id: server_id.clone(),
            server_name,
            server_url,
            auth_mode,
            authorize_url: None,
            error: None,
        });
        bridge.send(BridgeCommand::StartOAuthLogin { server_id });
    }

    fn open_pat_modal(&mut self, server_id: ServerId, bridge: &ClientBridge) {
        let server_name = bridge
            .server_entry(&server_id)
            .map(|e| e.profile.name.clone())
            .unwrap_or_else(|| server_id.as_str().to_owned());
        self.close_pat_modal();
        self.pat_modal = Some(PatModal {
            server_id,
            server_name,
            input: String::new(),
            reveal: false,
            submitting: false,
            error: None,
        });
    }

    fn close_pat_modal(&mut self) {
        if let Some(mut modal) = self.pat_modal.take() {
            zeroize_string(&mut modal.input);
        }
    }

    pub fn remember(&mut self, root: &Path) -> Result<(), String> {
        self.list
            .as_mut()
            .map_err(|error| error.clone())?
            .remember(root)
    }

    pub fn reopen(&mut self, root: &Path) -> Result<(), String> {
        self.list
            .as_mut()
            .map_err(|error| error.clone())?
            .reopen(root)
    }

    pub fn show_create(&mut self, current: Option<&Path>) {
        self.show_chooser(current);
        self.page = Page::Create;
        self.folder = current
            .and_then(Path::parent)
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| std::env::var("HOME").unwrap_or_default());
        self.focus = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.add_server = None;
        self.oauth_wait = None;
        self.close_pat_modal();
        self.vault_form = None;
        self.delete_vault = None;
        self.cancel_picker();
    }

    pub fn show_error(&mut self, error: String) {
        self.error = Some(error);
    }

    pub fn handle_event(&mut self, event: &BridgeEvent, bridge: &mut ClientBridge) {
        match event {
            BridgeEvent::RegistryLoaded { .. } => {
                self.registry_loaded = true;
            }
            BridgeEvent::ServerProbed { url, result, .. } => {
                if let Some(modal) = self.add_server.as_mut()
                    && modal.probed_url.as_deref() == Some(url.as_str())
                {
                    modal.probing = false;
                    modal.probe_result = Some(result.clone().map_err(|e| e.message));
                }
            }
            BridgeEvent::ServerSaved { result, .. } => {
                if let Some(modal) = self.add_server.take() {
                    match result {
                        Ok(profile) => {
                            let server_id = profile.id.clone();
                            let auth_mode = profile.auth_mode.unwrap_or(AuthMode::None);
                            if modal.pending_pat_after_save {
                                self.open_pat_modal(server_id, bridge);
                            } else if modal.pending_connect_after_save {
                                if auth_mode == AuthMode::None {
                                    bridge.send(BridgeCommand::RefreshServer { server_id });
                                } else {
                                    self.begin_oauth_flow(server_id, bridge);
                                }
                            } else {
                                bridge.send(BridgeCommand::RefreshServer { server_id });
                            }
                        }
                        Err(err) => {
                            self.error = Some(err.message.clone());
                        }
                    }
                }
            }
            BridgeEvent::OAuthAuthorizeReady {
                server_id,
                authorize_url,
                ..
            } => {
                if let Some(wait) = self.oauth_wait.as_mut()
                    && &wait.server_id == server_id
                {
                    wait.authorize_url = Some(authorize_url.clone());
                }
            }
            BridgeEvent::OAuthCancelled { server_id, .. }
                if self
                    .oauth_wait
                    .as_ref()
                    .is_some_and(|w| &w.server_id == server_id) =>
            {
                self.oauth_wait = None;
            }
            BridgeEvent::AuthSignedIn {
                server_id, result, ..
            } => {
                if self
                    .oauth_wait
                    .as_ref()
                    .is_some_and(|w| &w.server_id == server_id)
                {
                    match result {
                        Ok(_) => self.oauth_wait = None,
                        Err(err) => {
                            if let Some(w) = self.oauth_wait.as_mut() {
                                w.error = Some(err.message.clone());
                            }
                        }
                    }
                }
                if self
                    .pat_modal
                    .as_ref()
                    .is_some_and(|m| &m.server_id == server_id)
                {
                    match result {
                        Ok(_) => self.close_pat_modal(),
                        Err(err) => {
                            if let Some(m) = self.pat_modal.as_mut() {
                                m.submitting = false;
                                m.error = Some(err.message.clone());
                            }
                        }
                    }
                }
            }
            BridgeEvent::VaultSettingsLoaded {
                server_id,
                vault_id,
                result,
                ..
            } => {
                if let Some(form) = self.vault_form.as_mut()
                    && &form.server_id == server_id
                    && form
                        .editing
                        .as_ref()
                        .is_some_and(|(vid, _)| vid == vault_id)
                {
                    form.collab_loading = false;
                    match result {
                        Ok(dto) => form.collab_settings = Some(dto.collab.clone()),
                        Err(err) => form.error = Some(err.message.clone()),
                    }
                }
            }
            BridgeEvent::RemoteVaultCreated { result, .. }
            | BridgeEvent::RemoteVaultUpdated { result, .. } => {
                if let Some(form) = self.vault_form.as_mut() {
                    form.submitting = false;
                    match result {
                        Ok(_) => self.vault_form = None,
                        Err(err) => form.error = Some(err.message.clone()),
                    }
                }
            }
            BridgeEvent::VaultSettingsUpdated { result, .. } => {
                if let Some(form) = self.vault_form.as_mut() {
                    form.submitting = false;
                    match result {
                        Ok(_) => self.vault_form = None,
                        Err(err) => form.error = Some(err.message.clone()),
                    }
                }
            }
            BridgeEvent::RemoteVaultDeleted { result, .. } => {
                if let Some(modal) = self.delete_vault.as_mut() {
                    modal.submitting = false;
                    match result {
                        Ok(()) => self.delete_vault = None,
                        Err(err) => modal.error = Some(err.message.clone()),
                    }
                }
            }
            _ => {}
        }
    }

    fn cancel_picker(&mut self) {
        self.picker.cancel();
    }

    fn browse(&mut self) {
        if self.picker.active() {
            return;
        }
        let title = if self.page == Page::Create {
            "Choose vault location"
        } else {
            "Open folder as vault"
        };
        if let Err(error) = self
            .picker
            .start(Kind::Folder, Some(Path::new(&self.folder)), title)
        {
            self.error = Some(format!("{error}. Enter a folder path below."));
        }
    }

    fn poll_picker(&mut self) -> Option<PathBuf> {
        match self.picker.poll()? {
            Ok(Some(path)) => {
                self.folder = path.display().to_string();
                (self.page == Page::Open).then_some(path)
            }
            Ok(None) => None,
            Err(error) => {
                self.error = Some(error);
                None
            }
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        current: Option<&Path>,
        loading: bool,
        bridge: &mut ClientBridge,
    ) -> Option<SwitcherAction> {
        if !self.open {
            return None;
        }
        if !self.registry_loaded {
            self.registry_loaded = true;
            bridge.send(BridgeCommand::LoadRegistry);
        }
        if ui_probe::enabled() {
            if self.picker.active() && ctx.input(|input| input.key_pressed(egui::Key::Enter)) {
                self.parent_enter_observed = true;
            }
            ui_probe::metric(
                ctx,
                "vault-parent-enter-observed",
                if self.parent_enter_observed { 1.0 } else { 0.0 },
            );
        }
        let mut selected = self.poll_picker();
        let mut action: Option<SwitcherAction> = None;
        let mut close = false;
        let mut forget = None;
        let mut set_default: Option<PathBuf> = None;
        let mut clear_default = false;
        let has_nested_modal = self.add_server.is_some()
            || self.oauth_wait.is_some()
            || self.pat_modal.is_some()
            || self.vault_form.is_some()
            || self.delete_vault.is_some();

        let modal =
            egui::Modal::new(egui::Id::unique("vault-manager")).frame(theme::dialog_frame(ctx));
        let response = modal.show(ctx, |ui| {
            theme::dialog_style(ui);
            ui.style_mut().text_styles.insert(
                egui::TextStyle::Heading,
                FontId::new(14.0, egui::FontFamily::Name("semibold".into())),
            );
            let max_w = if cfg!(target_os = "android") {
                ctx.content_rect().width()
            } else {
                (ctx.content_rect().width() - 96.0).clamp(160.0, 620.0)
            };
            ui.set_width(max_w);
            ui.set_max_height((ctx.content_rect().height() - 96.0).max(160.0));
            let button = theme::dialog_header(ui, "Open another vault", "Close vault chooser");
            ui_probe::record(ctx, "vault-manager-close", button.rect);
            close |= button.clicked();
            let busy = loading || self.picker.active();
            let body_height = (ctx.content_rect().height() - 160.0 - if busy { 44.0 } else { 0.0 })
                .clamp(120.0, 520.0);
            let body = ScrollArea::vertical()
                .id_salt("vault-manager-body")
                .max_height(body_height)
                .content_margin(crate::theme::space::margin(
                    crate::theme::space::HAIRLINE,
                    crate::theme::space::HAIRLINE,
                ))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.add_enabled_ui(!busy, |ui| {
                        ui.label(RichText::new("Recent vaults").strong());
                        ScrollArea::vertical()
                            .id_salt("recent-vaults")
                            .max_height(208.0)
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.spacing_mut().item_spacing.y = crate::theme::space::XS;
                                if let Ok(list) = &self.list {
                                    if list.roots().is_empty() {
                                        ui.label(
                                            RichText::new("No vaults opened yet.").small().weak(),
                                        );
                                    }
                                    for root in list.roots() {
                                        let is_saved_default =
                                            self.saved_default.as_deref() == Some(root.as_path());
                                        let is_env_default =
                                            self.env_default.as_deref() == Some(root.as_path());
                                        ui.push_id(root, |ui| {
                                            ui.allocate_ui_with_layout(
                                                egui::vec2(ui.available_width(), 48.0),
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    let more = ui.menu_button(
                                                        theme::icon_image(
                                                            theme::Icon::More,
                                                            ui.visuals().text_color(),
                                                        ),
                                                        |ui| {
                                                            theme::menu_style(ui);
                                                            if is_saved_default {
                                                                let clear = ui.button(
                                                                    "Clear default vault",
                                                                );
                                                                ui_probe::record(
                                                                    ctx,
                                                                    format!(
                                                                        "vault-clear-default:{}",
                                                                        root.display()
                                                                    ),
                                                                    clear.rect,
                                                                );
                                                                if clear.clicked() {
                                                                    clear_default = true;
                                                                    ui.close();
                                                                }
                                                            } else {
                                                                let make_default = ui.button(
                                                                    "Set as default vault",
                                                                );
                                                                ui_probe::record(
                                                                    ctx,
                                                                    format!(
                                                                        "vault-set-default:{}",
                                                                        root.display()
                                                                    ),
                                                                    make_default.rect,
                                                                );
                                                                if make_default.clicked() {
                                                                    set_default =
                                                                        Some(root.clone());
                                                                    ui.close();
                                                                }
                                                            }
                                                            let remove =
                                                                ui.button("Remove from list");
                                                            ui_probe::record(
                                                                ctx,
                                                                format!(
                                                                    "vault-forget:{}",
                                                                    root.display()
                                                                ),
                                                                remove.rect,
                                                            );
                                                            if remove.clicked() {
                                                                forget = Some(root.clone());
                                                                ui.close();
                                                            }
                                                        },
                                                    );
                                                    ui_probe::record(
                                                        ctx,
                                                        format!("vault-more:{}", root.display()),
                                                        more.response.rect,
                                                    );
                                                    let width = ui.available_width();
                                                    let name = root
                                                        .file_name()
                                                        .unwrap_or(root.as_os_str())
                                                        .to_string_lossy();
                                                    let is_current = current == Some(root.as_path())
                                                        && !bridge.is_remote_active();
                                                    let mut label =
                                                        egui::text::LayoutJob::default();
                                                    label.append(
                                                        &name,
                                                        0.0,
                                                        egui::TextFormat {
                                                            font_id: FontId::proportional(14.0),
                                                            color: ui.visuals().text_color(),
                                                            ..Default::default()
                                                        },
                                                    );
                                                    if is_env_default || is_saved_default {
                                                        let tag = if is_env_default {
                                                            "  ·  Default (env)"
                                                        } else {
                                                            "  ·  Default"
                                                        };
                                                        label.append(
                                                            tag,
                                                            0.0,
                                                            egui::TextFormat {
                                                                font_id: FontId::proportional(12.0),
                                                                color: ui
                                                                    .visuals()
                                                                    .weak_text_color(),
                                                                ..Default::default()
                                                            },
                                                        );
                                                    }
                                                    label.append(
                                                        "\n",
                                                        0.0,
                                                        egui::TextFormat {
                                                            font_id: FontId::proportional(14.0),
                                                            color: ui.visuals().text_color(),
                                                            ..Default::default()
                                                        },
                                                    );
                                                    label.append(
                                                        &root.display().to_string(),
                                                        0.0,
                                                        egui::TextFormat {
                                                            font_id: FontId::proportional(12.0),
                                                            color: ui.visuals().weak_text_color(),
                                                            ..Default::default()
                                                        },
                                                    );
                                                    label.wrap.max_width = (width - 28.0).max(1.0);
                                                    label.wrap.max_rows = 2;
                                                    let galley = ui
                                                        .fonts_mut(|fonts| fonts.layout_job(label));
                                                    let button = ui.add_sized(
                                                        [width, theme::space::XXL + theme::space::L],
                                                        egui::Button::new("")
                                                            .left_text(egui::WidgetText::Galley(
                                                                galley,
                                                            ))
                                                            .selected(is_current),
                                                    );
                                                    ui_probe::record(
                                                        ctx,
                                                        format!("vault-recent:{}", root.display()),
                                                        button.rect,
                                                    );
                                                    if button.clicked() {
                                                        selected = Some(root.clone());
                                                    }
                                                    button
                                                        .on_hover_text(root.display().to_string());
                                                },
                                            );
                                        });
                                    }
                                }
                            });

                        // --- Remote Servers section ---
                        ui.add_space(theme::space::S);
                        ui.separator();
                        ui.add_space(theme::space::S);
                        self.show_remote_servers_section(ui, ctx, bridge, &mut action, &mut close);

                        ui.add_space(theme::space::S);
                        ui.separator();
                        match self.page {
                            Page::Home => {
                                let card = egui::Frame::group(ui.style())
                                    .inner_margin(crate::theme::space::margin(
                                        crate::theme::space::M,
                                        crate::theme::space::M,
                                    ))
                                    .show(ui, |ui| {
                                        if action_row(
                                            ui,
                                            "Open a folder",
                                            "Use an existing folder of notes.",
                                            "Open",
                                            "vault-open",
                                        ) {
                                            self.page = Page::Open;
                                            self.focus = true;
                                            self.browse();
                                        }
                                        ui.separator();
                                        if action_row(
                                            ui,
                                            "Create a vault",
                                            "Start a new folder for your notes.",
                                            "Create",
                                            "vault-create",
                                        ) {
                                            self.page = Page::Create;
                                            self.folder = current
                                                .and_then(Path::parent)
                                                .map(|path| path.display().to_string())
                                                .unwrap_or_else(|| {
                                                    std::env::var("HOME").unwrap_or_default()
                                                });
                                            self.focus = true;
                                        }
                                        ui.separator();
                                        ui.allocate_ui_with_layout(
                                            egui::vec2(ui.available_width(), 48.0),
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if self.saved_default.is_some() {
                                                    let clear = ui.add_sized(
                                                        [72.0, crate::theme::space::CONTROL],
                                                        egui::Button::new("Clear"),
                                                    );
                                                    ui_probe::record(
                                                        ctx,
                                                        "vault-clear-default",
                                                        clear.rect,
                                                    );
                                                    if clear.clicked() {
                                                        clear_default = true;
                                                    }
                                                }
                                                if let Some(current_root) = current
                                                    && !bridge.is_remote_active()
                                                    && self.saved_default.as_deref()
                                                        != Some(current_root)
                                                {
                                                    let use_current = ui.add_sized(
                                                        [96.0, crate::theme::space::CONTROL],
                                                        egui::Button::new("Use current"),
                                                    );
                                                    ui_probe::record(
                                                        ctx,
                                                        "vault-use-current-default",
                                                        use_current.rect,
                                                    );
                                                    if use_current.clicked() {
                                                        set_default =
                                                            Some(current_root.to_path_buf());
                                                    }
                                                }
                                                ui.vertical(|ui| {
                                                    ui.spacing_mut().item_spacing.y =
                                                        crate::theme::space::XS;
                                                    ui.label(
                                                        RichText::new("Default vault").strong(),
                                                    );
                                                    let detail = match (
                                                        &self.env_default,
                                                        &self.saved_default,
                                                    ) {
                                                        (Some(env), _) => format!(
                                                            "Environment override: {}",
                                                            env.display()
                                                        ),
                                                        (None, Some(saved)) => {
                                                            saved.display().to_string()
                                                        }
                                                        (None, None) => {
                                                            "Not set (reopens last opened vault)"
                                                                .to_string()
                                                        }
                                                    };
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(detail).small().weak(),
                                                        )
                                                        .truncate(),
                                                    )
                                                    .on_hover_text(
                                                        self.env_default
                                                            .as_ref()
                                                            .or(self.saved_default.as_ref())
                                                            .map(|path| path.display().to_string())
                                                            .unwrap_or_else(|| {
                                                                "Reopens the last opened vault on launch"
                                                                    .into()
                                                            }),
                                                    );
                                                });
                                            },
                                        );
                                    });
                                ui_probe::record(ctx, "vault-actions-card", card.response.rect);
                                ui_probe::record(ctx, "vault-actions-clip", ui.clip_rect());
                            }
                            Page::Open | Page::Create => {
                                let creating = self.page == Page::Create;
                                ui.label(
                                    RichText::new(if creating {
                                        "Create a vault"
                                    } else {
                                        "Open a folder"
                                    })
                                    .strong(),
                                );
                                if creating {
                                    ui.label("Vault name");
                                    self.focus =
                                        text_field(ui, "vault-name", &mut self.name, self.focus);
                                }
                                if creating {
                                    ui.label("Location");
                                }
                                ui.allocate_ui_with_layout(
                                    egui::vec2(ui.available_width(), crate::theme::space::CONTROL),
                                    Layout::right_to_left(Align::Center),
                                    |ui| {
                                        let browse = crate::theme::button(
                                            ui,
                                            "Browse…",
                                            crate::theme::Kind::Outline,
                                        );
                                        ui_probe::record(ctx, "vault-browse", browse.rect);
                                        if browse.clicked() {
                                            self.browse();
                                        }
                                        let focus = text_field(
                                            ui,
                                            "vault-folder",
                                            &mut self.folder,
                                            !creating && self.focus,
                                        );
                                        if !creating {
                                            self.focus = focus;
                                        }
                                    },
                                );
                                if creating {
                                    let destination = Path::new(&self.folder).join(&self.name);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!(
                                                "New vault: {}",
                                                destination.display()
                                            ))
                                            .small()
                                            .weak(),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(destination.display().to_string());
                                }
                                ui.add_space(crate::theme::space::S);
                                ui.allocate_ui_with_layout(
                                    egui::vec2(ui.available_width(), crate::theme::space::CONTROL),
                                    Layout::right_to_left(Align::Center),
                                    |ui| {
                                        let confirm = crate::theme::button(
                                            ui,
                                            if creating { "Create" } else { "Open" },
                                            crate::theme::Kind::Primary,
                                        );
                                        ui_probe::record(ctx, "vault-confirm", confirm.rect);
                                        let enter = ui.is_enabled()
                                            && ui.input_mut(|input| {
                                                input.consume_key(
                                                    egui::Modifiers::NONE,
                                                    egui::Key::Enter,
                                                )
                                            });
                                        if confirm.clicked() || enter {
                                            let result = if creating {
                                                vaults::create(Path::new(&self.folder), &self.name)
                                            } else {
                                                vaults::folder(Path::new(&self.folder))
                                            };
                                            match result {
                                                Ok(root) => selected = Some(root),
                                                Err(error) => self.error = Some(error),
                                            }
                                        }
                                        let back = crate::theme::button(
                                            ui,
                                            "Back",
                                            crate::theme::Kind::Ghost,
                                        );
                                        ui_probe::record(ctx, "vault-back", back.rect);
                                        if back.clicked() {
                                            self.page = Page::Home;
                                            self.error = None;
                                        }
                                    },
                                );
                            }
                        }
                    });
                });
            ui_probe::record(ctx, "vault-body", body.inner_rect);
            ui_probe::metric(
                ctx,
                "vault-body-overflow",
                (body.content_size.y - body.inner_rect.height()).max(0.0),
            );
            if busy {
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), crate::theme::space::CONTROL),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        let cancel = ui.add_sized(
                            [96.0, crate::theme::space::CONTROL],
                            egui::Button::new("Cancel"),
                        );
                        ui_probe::record(ctx, "vault-cancel", cancel.rect);
                        close |= cancel.clicked();
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let spinner = ui.add(egui::Spinner::new().size(theme::space::ICON_SM));
                            ui_probe::record(ctx, "vault-loading-spinner", spinner.rect);
                            ui.label(
                                RichText::new(if loading {
                                    "Opening your notes…"
                                } else {
                                    "Choose a folder in the file browser…"
                                })
                                .small()
                                .weak(),
                            );
                        });
                    },
                );
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        });
        ui_probe::record(ctx, "vault-manager", response.response.rect);
        ui_probe::record(ctx, "server-manager", response.response.rect);

        // Render nested remote modals above the main switcher modal.
        self.show_add_server_modal(ctx, bridge);
        self.show_oauth_wait_modal(ctx, bridge);
        self.show_pat_modal(ctx, bridge);
        self.show_remote_vault_form_modal(ctx, bridge);
        self.show_delete_remote_vault_modal(ctx, bridge);

        if let Some((server_id, vault_id)) = self.pending_open_vault.take() {
            action = Some(SwitcherAction::Remote {
                server_id,
                vault_id,
            });
            close = true;
        }

        if forget.is_some() || selected.is_some() || action.is_some() {
            ctx.request_repaint();
        }
        if let Some(root) = forget
            && let Ok(list) = &mut self.list
            && let Err(error) = list.forget(&root)
        {
            self.error = Some(error);
        }
        if let Some(root) = set_default {
            match vaults::set_default_vault(&root) {
                Ok(saved) => {
                    self.saved_default = Some(saved);
                    self.list = Vaults::open();
                    self.error = None;
                }
                Err(error) => self.error = Some(error),
            }
            ctx.request_repaint();
        }
        if clear_default {
            match vaults::clear_default_vault() {
                Ok(()) => {
                    self.saved_default = None;
                    self.list = Vaults::open();
                    self.error = None;
                }
                Err(error) => self.error = Some(error),
            }
            ctx.request_repaint();
        }
        if let Some(action) = action {
            self.close();
            return Some(action);
        }
        if close || (!has_nested_modal && response.should_close()) {
            self.close();
            return None;
        }
        let selected = selected.and_then(|root| match vaults::folder(&root) {
            Ok(root) => Some(root),
            Err(error) => {
                self.error = Some(error);
                None
            }
        });
        if let Some(error) = self.error.take() {
            crate::notices::report(ctx, error);
        }
        selected.map(SwitcherAction::Local)
    }

    fn show_remote_servers_section(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
        action: &mut Option<SwitcherAction>,
        close: &mut bool,
    ) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Remote servers").strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let add = theme::button(ui, "+ Add server…", theme::Kind::Outline);
                ui_probe::record(ctx, "server-add", add.rect);
                if add.clicked() {
                    self.add_server = Some(AddServerModal::default());
                }
            });
        });

        let entries: Vec<_> = bridge.server_entries().values().cloned().collect();
        if entries.is_empty() {
            ui.add_space(theme::space::XS);
            ui.weak(
                "Connect to a remote Rustidian server or local daemon to browse shared vaults.",
            );
            return;
        }

        let active_remote_key = bridge
            .active_remote()
            .map(|a| (a.server_id.clone(), a.vault_id.clone()));

        ui.add_space(theme::space::XS);
        for entry in entries {
            let sid = entry.profile.id.clone();
            let sid_str = sid.as_str().to_owned();
            let collapsed = self.collapsed_servers.contains(&sid);
            let auth_mode = entry
                .capabilities
                .as_ref()
                .map(|c| c.auth_mode)
                .or(entry.profile.auth_mode)
                .unwrap_or(AuthMode::None);
            let realtime_collab = entry
                .capabilities
                .as_ref()
                .is_some_and(|c| c.features.realtime_collab);
            let max_editors = entry
                .capabilities
                .as_ref()
                .map_or(32, |c| c.limits.max_collab_editors_per_note);

            egui::Frame::group(ui.style())
                .inner_margin(theme::space::margin(theme::space::M, theme::space::S))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    let header = ui.horizontal(|ui| {
                        let toggle = ui.small_button(if collapsed { "▸" } else { "▾" });
                        if toggle.clicked() {
                            if collapsed {
                                self.collapsed_servers.remove(&sid);
                            } else {
                                self.collapsed_servers.insert(sid.clone());
                            }
                        }
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = theme::space::XXS;
                            ui.horizontal_wrapped(|ui| {
                                ui.strong(&entry.profile.name);
                                let badge_rect = status_badge(ui, &entry.status);
                                ui_probe::record(
                                    ctx,
                                    format!("server-status:{sid_str}"),
                                    badge_rect,
                                );
                            });
                            ui.weak(&entry.profile.url);
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let more = ui.menu_button(
                                theme::icon_image(theme::Icon::More, ui.visuals().text_color()),
                                |ui| {
                                    theme::menu_style(ui);
                                    if ui.button("Refresh vaults").clicked() {
                                        bridge.send(BridgeCommand::RefreshServer {
                                            server_id: sid.clone(),
                                        });
                                        ui.close();
                                    }
                                    if auth_mode != AuthMode::None {
                                        if entry.status == ServerStatus::Connected {
                                            if ui.button("Sign out").clicked() {
                                                bridge.send(BridgeCommand::SignOut {
                                                    server_id: sid.clone(),
                                                });
                                                ui.close();
                                            }
                                        } else {
                                            if ui.button("Sign in with OAuth…").clicked() {
                                                self.begin_oauth_flow(sid.clone(), bridge);
                                                ui.close();
                                            }
                                            if ui.button("Sign in with PAT…").clicked() {
                                                self.open_pat_modal(sid.clone(), bridge);
                                                ui.close();
                                            }
                                        }
                                    }
                                    if ui.button("Edit server…").clicked() {
                                        self.add_server = Some(AddServerModal {
                                            editing_id: Some(sid.clone()),
                                            url: entry.profile.url.clone(),
                                            name: entry.profile.name.clone(),
                                            allow_insecure_http: entry.profile.allow_insecure_http,
                                            ..Default::default()
                                        });
                                        ui.close();
                                    }
                                    if ui.button("Account & Server settings…").clicked() {
                                        *action =
                                            Some(SwitcherAction::AccountSettings(sid.clone()));
                                        *close = true;
                                        ui.close();
                                    }
                                    ui.separator();
                                    if ui.button("Remove server").clicked() {
                                        bridge.send(BridgeCommand::RemoveServer {
                                            server_id: sid.clone(),
                                        });
                                        ui.close();
                                    }
                                },
                            );
                            ui_probe::record(
                                ctx,
                                format!("server-more:{sid_str}"),
                                more.response.rect,
                            );

                            if matches!(
                                entry.status,
                                ServerStatus::SignedOut | ServerStatus::AuthRequired
                            ) && auth_mode != AuthMode::None
                            {
                                let signin = theme::button(ui, "Sign in", theme::Kind::Primary);
                                ui_probe::record(
                                    ctx,
                                    format!("server-signin:{sid_str}"),
                                    signin.rect,
                                );
                                if signin.clicked() {
                                    self.begin_oauth_flow(sid.clone(), bridge);
                                }
                            } else if matches!(entry.status, ServerStatus::Offline(_))
                                && theme::button(ui, "Retry", theme::Kind::Outline).clicked()
                            {
                                bridge.send(BridgeCommand::RefreshServer {
                                    server_id: sid.clone(),
                                });
                            }
                        });
                    });
                    ui_probe::record(ctx, format!("server-row:{sid_str}"), header.response.rect);

                    if let Some(principal) = &entry.principal {
                        ui.weak(format!(
                            "Signed in as {} ({}) · {}",
                            principal.username,
                            principal.role.as_str(),
                            auth_mode_label(auth_mode)
                        ));
                    } else if let Some(err) = &entry.last_error {
                        ui.colored_label(ui.visuals().warn_fg_color, err);
                    }

                    if !collapsed && entry.status == ServerStatus::Connected {
                        ui.add_space(theme::space::XS);
                        for vault in &entry.vaults {
                            self.show_remote_vault_row(
                                ui,
                                ctx,
                                bridge,
                                &sid,
                                vault,
                                &entry,
                                active_remote_key.as_ref(),
                                realtime_collab,
                                max_editors,
                                auth_mode,
                            );
                        }

                        let can_create_vault = auth_mode == AuthMode::None
                            || (entry.principal.as_ref().is_some_and(|p| p.role.is_admin())
                                && bridge.has_scope(&sid, OAuthScope::VaultsWrite));
                        if can_create_vault {
                            ui.add_space(theme::space::XS);
                            let create =
                                theme::button(ui, "+ Create remote vault…", theme::Kind::Ghost);
                            ui_probe::record(
                                ctx,
                                format!("server-vault-create:{sid_str}"),
                                create.rect,
                            );
                            if create.clicked() {
                                self.vault_form = Some(RemoteVaultFormModal {
                                    server_id: sid.clone(),
                                    editing: None,
                                    name: String::new(),
                                    slug: String::new(),
                                    subdir: String::new(),
                                    default_permission: VaultPermission::None,
                                    pinned: false,
                                    collab_supported: false,
                                    collab_settings: None,
                                    collab_loading: false,
                                    max_server_editors: max_editors,
                                    submitting: false,
                                    error: None,
                                });
                            }
                        }
                    }
                });
            ui.add_space(theme::space::XS);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn show_remote_vault_row(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
        vault: &VaultSummary,
        entry: &crate::client_bridge::ServerEntryState,
        active_remote_key: Option<&(ServerId, VaultId)>,
        realtime_collab: bool,
        max_editors: u32,
        auth_mode: AuthMode,
    ) {
        let sid_str = server_id.as_str();
        let vid_str = vault.id.as_str();
        let is_current = active_remote_key.is_some_and(|(s, v)| s == server_id && v == &vault.id);
        let editors = entry.vault_editors.get(&vault.id).copied().unwrap_or(0);
        let can_manage = auth_mode == AuthMode::None
            || ((vault.permission.can_admin()
                || entry.principal.as_ref().is_some_and(|p| p.role.is_admin()))
                && bridge.has_scope(server_id, OAuthScope::VaultsWrite));

        ui.horizontal(|ui| {
            let label = format!(
                "{} · {} · {} notes",
                vault.name,
                vault.permission.as_str(),
                vault.note_count
            );
            let btn = ui.add(
                egui::Button::new(label)
                    .selected(is_current)
                    .min_size(egui::vec2(0.0, theme::space::ROW)),
            );
            ui_probe::record(ctx, format!("server-vault:{sid_str}/{vid_str}"), btn.rect);
            if btn.clicked() {
                self.pending_open_vault = Some((server_id.clone(), vault.id.clone()));
            }
            if realtime_collab && editors > 0 {
                let badge = role_badge(ui, &format!("{editors} editing"));
                ui_probe::record(
                    ctx,
                    format!("server-vault-editors:{sid_str}/{vid_str}"),
                    badge,
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let more = ui.menu_button(
                    theme::icon_image(theme::Icon::More, ui.visuals().text_color()),
                    |ui| {
                        theme::menu_style(ui);
                        if can_manage {
                            if ui.button("Edit vault & collaboration settings…").clicked() {
                                self.vault_form = Some(RemoteVaultFormModal {
                                    server_id: server_id.clone(),
                                    editing: Some((vault.id.clone(), None)),
                                    name: vault.name.clone(),
                                    slug: vault.id.as_str().to_owned(),
                                    subdir: String::new(),
                                    default_permission: VaultPermission::None,
                                    pinned: vault.pinned,
                                    collab_supported: realtime_collab,
                                    collab_settings: Some(VaultCollabSettings::default()),
                                    collab_loading: realtime_collab,
                                    max_server_editors: max_editors,
                                    submitting: false,
                                    error: None,
                                });
                                if realtime_collab {
                                    bridge.send(BridgeCommand::LoadVaultSettings {
                                        server_id: server_id.clone(),
                                        vault_id: vault.id.clone(),
                                    });
                                }
                                ui.close();
                            }
                            if ui.button("Remove vault from server…").clicked() {
                                self.delete_vault = Some(DeleteRemoteVaultModal {
                                    server_id: server_id.clone(),
                                    vault_id: vault.id.clone(),
                                    vault_name: vault.name.clone(),
                                    delete_files: false,
                                    confirm_name: String::new(),
                                    submitting: false,
                                    error: None,
                                });
                                ui.close();
                            }
                        } else {
                            ui.weak("Read/write access only");
                        }
                    },
                );
                ui_probe::record(
                    ctx,
                    format!("server-vault-more:{sid_str}/{vid_str}"),
                    more.response.rect,
                );
            });
        });
    }

    fn show_add_server_modal(&mut self, ctx: &egui::Context, bridge: &mut ClientBridge) {
        let Some(modal_state) = self.add_server.as_mut() else {
            return;
        };
        let mut close = false;
        let mut save_and_connect = false;
        let mut save_and_pat = false;
        let mut trigger_probe = false;

        let modal =
            egui::Modal::new(egui::Id::unique("server-add-modal")).frame(theme::dialog_frame(ctx));
        let resp = modal.show(ctx, |ui| {
            theme::dialog_style(ui);
            ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 480.0));
            let title = if modal_state.editing_id.is_some() {
                "Edit remote server"
            } else {
                "Add remote server"
            };
            close |= theme::dialog_header(ui, title, "Close").clicked();

            ui.label("Server URL");
            let url_resp = ui.add(
                theme::text_field(
                    TextEdit::singleline(&mut modal_state.url)
                        .hint_text("https://notes.example.com or http://127.0.0.1:4193")
                        .desired_width(f32::INFINITY),
                ),
            );
            ui_probe::record(ctx, "server-add-url", url_resp.rect);
            if url_resp.changed() {
                modal_state.probe_result = None;
            }

            ui.label("Display name (optional)");
            let name_resp = ui.add(
                theme::text_field(
                    TextEdit::singleline(&mut modal_state.name)
                        .hint_text("Home Server")
                        .desired_width(f32::INFINITY),
                ),
            );
            ui_probe::record(ctx, "server-add-name", name_resp.rect);

            let needs_opt_in = url_requires_insecure_opt_in(&modal_state.url);
            if needs_opt_in {
                ui.add_space(theme::space::XS);
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    "Plain HTTP on a non-loopback address sends credentials and notes unencrypted.",
                );
                let optin = ui.checkbox(
                    &mut modal_state.allow_insecure_http,
                    "I understand and trust this private network",
                );
                ui_probe::record(ctx, "server-add-insecure-optin", optin.rect);
            }

            let url_valid = can_submit_server_url(&modal_state.url, modal_state.allow_insecure_http);

            ui.add_space(theme::space::XS);
            ui.horizontal(|ui| {
                let test_btn = ui
                    .add_enabled_ui(url_valid && !modal_state.probing, |ui| {
                        theme::button(ui, "Test connection", theme::Kind::Outline)
                    })
                    .inner;
                if test_btn.clicked() {
                    trigger_probe = true;
                }
                if modal_state.probing {
                    ui.add(egui::Spinner::new().size(theme::space::ICON_SM));
                    ui.weak("Testing connection…");
                }
            });

            // Probe status summary box
            let probe_box = egui::Frame::new()
                .fill(ui.visuals().faint_bg_color)
                .corner_radius(theme::radius::CONTROL)
                .inner_margin(theme::space::margin(theme::space::M, theme::space::S))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    match &modal_state.probe_result {
                        Some(Ok(info)) => {
                            ui.label(
                                RichText::new(format!(
                                    "Connected to rustidian-server v{} (API {}) · {} ms",
                                    info.capabilities.version,
                                    info.capabilities.api_version,
                                    info.rtt_ms
                                ))
                                .color(theme::accent(ui)),
                            );
                            ui.weak(format!(
                                "Auth mode: {}",
                                auth_mode_label(info.capabilities.auth_mode)
                            ));
                            if needs_opt_in && info.capabilities.auth_mode != AuthMode::None {
                                ui.colored_label(
                                    ui.visuals().warn_fg_color,
                                    "HTTPS is required for OAuth 2.1 sign-in on non-loopback servers.",
                                );
                            }
                        }
                        Some(Err(err)) => {
                            ui.colored_label(ui.visuals().error_fg_color, err);
                        }
                        None => {
                            ui.weak("Click 'Test connection' or Connect to probe server capabilities.");
                        }
                    }
                });
            ui_probe::record(ctx, "server-add-probe-status", probe_box.response.rect);

            let detected_auth = modal_state
                .probe_result
                .as_ref()
                .and_then(|r| r.as_ref().ok())
                .map(|p| p.capabilities.auth_mode);
            let submit_label = match detected_auth {
                Some(AuthMode::OAuth2Embedded | AuthMode::OAuth2External) => "Sign in…",
                _ => "Connect",
            };

            ui.add_space(theme::space::S);
            ui.horizontal(|ui| {
                let pat_btn = ui
                    .add_enabled_ui(url_valid, |ui| {
                        theme::button(ui, "Use Personal Access Token", theme::Kind::Ghost)
                    })
                    .inner;
                ui_probe::record(ctx, "server-add-use-pat", pat_btn.rect);
                if pat_btn.clicked() {
                    save_and_pat = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let submit = ui
                        .add_enabled_ui(url_valid && !modal_state.probing, |ui| {
                            theme::button(ui, submit_label, theme::Kind::Primary)
                        })
                        .inner;
                    ui_probe::record(ctx, "server-add-submit", submit.rect);
                    let cancel = theme::button(ui, "Cancel", theme::Kind::Outline);
                    if submit.clicked() {
                        save_and_connect = true;
                    }
                    if cancel.clicked() {
                        close = true;
                    }
                });
            });
        });

        if trigger_probe && let Some(modal_state) = self.add_server.as_mut() {
            modal_state.probing = true;
            modal_state.probed_url = Some(modal_state.url.trim().to_owned());
            modal_state.probe_result = None;
            bridge.send(BridgeCommand::ProbeServer {
                url: modal_state.url.trim().to_owned(),
                allow_insecure_http: modal_state.allow_insecure_http,
            });
        }

        if (save_and_connect || save_and_pat)
            && let Some(modal_state) = self.add_server.as_mut()
        {
            match validate_server_url(&modal_state.url, modal_state.allow_insecure_http, false) {
                Ok(validated) => {
                    let server_id = modal_state
                        .editing_id
                        .clone()
                        .unwrap_or_else(|| derive_server_id(&validated.normalized));
                    let display_name = if modal_state.name.trim().is_empty() {
                        derive_server_display_name(&validated.normalized)
                    } else {
                        modal_state.name.trim().to_owned()
                    };
                    let auth_mode = modal_state
                        .probe_result
                        .as_ref()
                        .and_then(|r| r.as_ref().ok())
                        .map(|p| p.capabilities.auth_mode);
                    modal_state.pending_connect_after_save = save_and_connect;
                    modal_state.pending_pat_after_save = save_and_pat;
                    let profile = ServerProfile {
                        id: server_id,
                        name: display_name,
                        url: validated.normalized,
                        allow_insecure_http: modal_state.allow_insecure_http,
                        auth_mode,
                        pinned_vaults: Vec::new(),
                        created_at: Utc::now(),
                    };
                    bridge.send(BridgeCommand::AddOrUpdateServer { profile });
                }
                Err(err) => {
                    modal_state.probe_result = Some(Err(err.to_string()));
                }
            }
        }

        if close || resp.should_close() {
            self.add_server = None;
        }
    }

    fn show_oauth_wait_modal(&mut self, ctx: &egui::Context, bridge: &mut ClientBridge) {
        let Some(wait) = self.oauth_wait.as_mut() else {
            return;
        };
        let mut cancel_flow = false;
        let mut switch_to_pat = None;
        let server_id = wait.server_id.clone();

        let modal = egui::Modal::new(egui::Id::unique("server-auth-wait-modal"))
            .frame(theme::dialog_frame(ctx));
        let resp = modal.show(ctx, |ui| {
            theme::dialog_style(ui);
            ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 460.0));
            cancel_flow |=
                theme::dialog_header(ui, &format!("Sign in to {}", wait.server_name), "Cancel")
                    .clicked();

            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(theme::space::ICON_SM));
                ui.label("Waiting for you to finish signing in in your browser…");
            });
            ui.weak(format!("Server: {}", wait.server_url));
            ui.weak(format!("Mode: {}", auth_mode_label(wait.auth_mode)));

            if let Some(err) = &wait.error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }

            ui.add_space(theme::space::S);
            ui.horizontal_wrapped(|ui| {
                let copy = ui
                    .add_enabled_ui(wait.authorize_url.is_some(), |ui| {
                        theme::button(ui, "Copy sign-in link", theme::Kind::Outline)
                    })
                    .inner;
                ui_probe::record(ctx, "server-auth-copy-link", copy.rect);
                if copy.clicked()
                    && let Some(url) = &wait.authorize_url
                {
                    ctx.copy_text(url.clone());
                }

                let reopen = ui
                    .add_enabled_ui(wait.authorize_url.is_some(), |ui| {
                        theme::button(ui, "Reopen", theme::Kind::Outline)
                    })
                    .inner;
                if reopen.clicked()
                    && let Some(url) = &wait.authorize_url
                {
                    ctx.open_url(egui::OpenUrl::new_tab(url));
                }
            });

            ui.add_space(theme::space::S);
            ui.horizontal(|ui| {
                if theme::button(ui, "Sign in with Personal Access Token", theme::Kind::Ghost)
                    .clicked()
                {
                    switch_to_pat = Some(server_id.clone());
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let cancel = theme::button(ui, "Cancel", theme::Kind::Outline);
                    ui_probe::record(ctx, "server-auth-cancel", cancel.rect);
                    if cancel.clicked() {
                        cancel_flow = true;
                    }
                });
            });
        });
        ui_probe::record(ctx, "server-auth-wait", resp.response.rect);

        if let Some(sid) = switch_to_pat {
            bridge.send(BridgeCommand::CancelOAuthLogin {
                server_id: sid.clone(),
            });
            self.oauth_wait = None;
            self.open_pat_modal(sid, bridge);
        } else if cancel_flow || resp.should_close() {
            bridge.send(BridgeCommand::CancelOAuthLogin { server_id });
            self.oauth_wait = None;
        }
    }

    fn show_pat_modal(&mut self, ctx: &egui::Context, bridge: &mut ClientBridge) {
        let Some(pat) = self.pat_modal.as_mut() else {
            return;
        };
        let mut close = false;
        let mut submit_pat = false;

        let modal =
            egui::Modal::new(egui::Id::unique("server-pat-modal")).frame(theme::dialog_frame(ctx));
        let resp = modal.show(ctx, |ui| {
            theme::dialog_style(ui);
            ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 460.0));
            close |= theme::dialog_header(
                ui,
                &format!("Sign in with PAT — {}", pat.server_name),
                "Close",
            )
            .clicked();

            ui.label("Personal Access Token (rstd_pat_…)");
            let field = ui.add(theme::text_field(
                TextEdit::singleline(&mut pat.input)
                    .password(!pat.reveal)
                    .hint_text("rstd_pat_…")
                    .desired_width(f32::INFINITY),
            ));
            ui_probe::record(ctx, "server-pat-input", field.rect);
            ui.checkbox(&mut pat.reveal, "Show token");

            let trimmed = pat.input.trim();
            let format_ok = trimmed.starts_with("rstd_pat_") && trimmed.len() >= 12;
            if !trimmed.is_empty() && !format_ok {
                ui.colored_label(ui.visuals().warn_fg_color, "Tokens start with rstd_pat_.");
            }
            if let Some(err) = &pat.error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }

            ui.add_space(theme::space::S);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let submit = ui
                        .add_enabled_ui(format_ok && !pat.submitting, |ui| {
                            theme::button(ui, "Sign in", theme::Kind::Primary)
                        })
                        .inner;
                    ui_probe::record(ctx, "server-pat-submit", submit.rect);
                    let cancel = theme::button(ui, "Cancel", theme::Kind::Outline);
                    if submit.clicked() {
                        submit_pat = true;
                    }
                    if cancel.clicked() {
                        close = true;
                    }
                });
            });
        });

        if submit_pat && let Some(pat) = self.pat_modal.as_mut() {
            pat.submitting = true;
            pat.error = None;
            let secret = SecretString::new(pat.input.trim().to_owned());
            zeroize_string(&mut pat.input);
            bridge.send(BridgeCommand::SignInWithPat {
                server_id: pat.server_id.clone(),
                pat: secret,
            });
        }
        if close || resp.should_close() {
            self.close_pat_modal();
        }
    }

    fn show_remote_vault_form_modal(&mut self, ctx: &egui::Context, bridge: &mut ClientBridge) {
        let Some(form) = self.vault_form.as_mut() else {
            return;
        };
        let mut close = false;
        let mut submit = false;
        let editing = form.editing.is_some();

        let modal = egui::Modal::new(egui::Id::unique("server-vault-form-modal"))
            .frame(theme::dialog_frame(ctx));
        let resp = modal.show(ctx, |ui| {
            theme::dialog_style(ui);
            ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 520.0));
            close |= theme::dialog_header(
                ui,
                if editing {
                    "Edit remote vault"
                } else {
                    "Create remote vault"
                },
                "Close",
            )
            .clicked();

            ScrollArea::vertical()
                .max_height((ctx.content_rect().height() - 220.0).clamp(160.0, 460.0))
                .show(ui, |ui| {
                    ui.label("Vault name");
                    let name = ui.add(theme::text_field(
                        TextEdit::singleline(&mut form.name)
                            .hint_text("Work Vault")
                            .desired_width(f32::INFINITY),
                    ));
                    ui_probe::record(ctx, "server-vault-form-name", name.rect);

                    if !editing {
                        ui.label("Vault ID (optional slug)");
                        ui.add(theme::text_field(
                            TextEdit::singleline(&mut form.slug)
                                .hint_text("work-vault")
                                .desired_width(f32::INFINITY),
                        ));
                        ui.label("Subdirectory (optional)");
                        ui.add(theme::text_field(
                            TextEdit::singleline(&mut form.subdir).desired_width(f32::INFINITY),
                        ));
                    } else {
                        ui.checkbox(&mut form.pinned, "Pin vault");
                    }

                    ui.label("Default access for members");
                    egui::ComboBox::from_id_salt("server-vault-default-perm")
                        .icon(theme::combo_chevron)
                        .selected_text(form.default_permission.as_str())
                        .show_ui(ui, |ui| {
                            theme::menu_style(ui);
                            for perm in [
                                VaultPermission::None,
                                VaultPermission::Read,
                                VaultPermission::Write,
                                VaultPermission::Admin,
                            ] {
                                ui.selectable_value(
                                    &mut form.default_permission,
                                    perm,
                                    perm.as_str(),
                                );
                            }
                        });

                    if editing && form.collab_supported {
                        ui.add_space(theme::space::M);
                        ui.strong("Collaboration settings");
                        ui.add_space(theme::space::XS);
                        if form.collab_loading {
                            ui.horizontal(|ui| {
                                ui.add(egui::Spinner::new().size(theme::space::ICON_SM));
                                ui.weak("Loading collaboration settings…");
                            });
                        } else if let Some(collab) = form.collab_settings.as_mut() {
                            collab_ui::show_vault_collab_settings(
                                ui,
                                collab,
                                form.max_server_editors,
                                form.submitting,
                                None,
                                false,
                            );
                        }
                    }
                });

            if let Some(err) = &form.error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }

            let name_ok = !form.name.trim().is_empty() && form.name.trim().len() <= 128;
            ui.add_space(theme::space::S);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let btn = ui
                        .add_enabled_ui(name_ok && !form.submitting, |ui| {
                            theme::button(
                                ui,
                                if editing {
                                    "Save changes"
                                } else {
                                    "Create vault"
                                },
                                theme::Kind::Primary,
                            )
                        })
                        .inner;
                    ui_probe::record(ctx, "server-vault-form-submit", btn.rect);
                    let cancel = theme::button(ui, "Cancel", theme::Kind::Outline);
                    if btn.clicked() {
                        submit = true;
                    }
                    if cancel.clicked() {
                        close = true;
                    }
                });
            });
        });

        if submit && let Some(form) = self.vault_form.as_mut() {
            form.submitting = true;
            form.error = None;
            if let Some((vault_id, etag)) = form.editing.clone() {
                bridge.send(BridgeCommand::UpdateRemoteVault {
                    server_id: form.server_id.clone(),
                    vault_id: vault_id.clone(),
                    request: UpdateVaultRequest {
                        name: Some(form.name.trim().to_owned()),
                        pinned: Some(form.pinned),
                        default_permission: Some(form.default_permission),
                    },
                    expected_etag: etag,
                });
                if form.collab_supported
                    && let Some(collab) = &form.collab_settings
                {
                    bridge.send(BridgeCommand::UpdateVaultSettings {
                        server_id: form.server_id.clone(),
                        vault_id,
                        patch: Box::new(VaultSettingsPatch {
                            collab: Some(VaultCollabSettingsPatch {
                                enabled: Some(collab.enabled),
                                max_editors_per_note: Some(collab.max_editors_per_note),
                                flush_debounce_ms: Some(collab.flush_debounce_ms),
                                show_agent_presence: Some(collab.show_agent_presence),
                                excalidraw_crdt: Some(collab.excalidraw_crdt),
                            }),
                            ..Default::default()
                        }),
                    });
                }
            } else {
                let slug = form.slug.trim();
                let subdir = form.subdir.trim();
                let id = (!slug.is_empty()).then(|| VaultId::new(slug.to_owned()));
                bridge.send(BridgeCommand::CreateRemoteVault {
                    server_id: form.server_id.clone(),
                    request: CreateVaultRequest {
                        id,
                        name: form.name.trim().to_owned(),
                        subdir: (!subdir.is_empty()).then(|| subdir.to_owned()),
                        create_if_missing: true,
                        default_permission: form.default_permission,
                    },
                });
            }
        }

        if close || resp.should_close() {
            self.vault_form = None;
        }
    }

    fn show_delete_remote_vault_modal(&mut self, ctx: &egui::Context, bridge: &mut ClientBridge) {
        let Some(modal_state) = self.delete_vault.as_mut() else {
            return;
        };
        let mut close = false;
        let mut confirm_delete = false;

        let modal = egui::Modal::new(egui::Id::unique("server-vault-delete-modal"))
            .frame(theme::dialog_frame(ctx));
        let resp = modal.show(ctx, |ui| {
            theme::dialog_style(ui);
            ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 460.0));
            close |= theme::dialog_header(ui, "Remove remote vault?", "Close").clicked();
            ui.label(format!(
                "Remove '{}' from the server catalog? Markdown files on the server disk will NOT be deleted unless you check the option below.",
                modal_state.vault_name
            ));
            ui.checkbox(
                &mut modal_state.delete_files,
                "Also permanently delete Markdown files on server disk",
            );
            if modal_state.delete_files {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!(
                        "Type '{}' to confirm permanent file deletion:",
                        modal_state.vault_name
                    ),
                );
                ui.add(
                    theme::text_field(
                        TextEdit::singleline(&mut modal_state.confirm_name)
                            .hint_text(&modal_state.vault_name)
                            .desired_width(f32::INFINITY),
                    ),
                );
            }
            if let Some(err) = &modal_state.error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }
            let ready = !modal_state.delete_files
                || modal_state.confirm_name == modal_state.vault_name;
            ui.add_space(theme::space::S);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let confirm = ui
                        .add_enabled_ui(ready && !modal_state.submitting, |ui| {
                            theme::button(
                                ui,
                                if modal_state.delete_files {
                                    "Delete files & vault"
                                } else {
                                    "Unregister vault"
                                },
                                theme::Kind::Destructive,
                            )
                        })
                        .inner;
                    ui_probe::record(ctx, "server-vault-delete-confirm", confirm.rect);
                    let cancel = theme::button(ui, "Cancel", theme::Kind::Outline);
                    if confirm.clicked() {
                        confirm_delete = true;
                    }
                    if cancel.clicked() {
                        close = true;
                    }
                });
            });
        });

        if confirm_delete && let Some(modal_state) = self.delete_vault.as_mut() {
            modal_state.submitting = true;
            modal_state.error = None;
            bridge.send(BridgeCommand::DeleteRemoteVault {
                server_id: modal_state.server_id.clone(),
                vault_id: modal_state.vault_id.clone(),
                delete_files: modal_state.delete_files,
            });
        }
        if close || resp.should_close() {
            self.delete_vault = None;
        }
    }
}

fn derive_server_id(normalized_url: &str) -> ServerId {
    let mut slug: String = normalized_url
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while slug.contains("--") {
        slug = slug.replace("--", "-");
    }
    let slug = slug.trim_matches('-').to_owned();
    let base = if slug.is_empty() {
        "server".to_owned()
    } else {
        slug.chars().take(48).collect()
    };
    ServerId::new(base)
}

fn derive_server_display_name(normalized_url: &str) -> String {
    if normalized_url.starts_with("unix://") {
        return "Local Daemon".into();
    }
    url::Url::parse(normalized_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| normalized_url.to_owned())
}

fn action_row(ui: &mut egui::Ui, title: &str, detail: &str, caption: &str, probe: &str) -> bool {
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), 48.0),
        Layout::right_to_left(Align::Center),
        |ui| {
            let button = ui.add_sized(
                [96.0, crate::theme::space::CONTROL],
                egui::Button::new(caption),
            );
            ui_probe::record(ui.ctx(), probe, button.rect);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = crate::theme::space::XS;
                ui.label(RichText::new(title).strong());
                ui.label(RichText::new(detail).small().weak());
            });
            button.clicked()
        },
    )
    .inner
}

fn text_field(ui: &mut egui::Ui, name: &str, text: &mut String, focus: bool) -> bool {
    let id = ui.make_persistent_id(name);
    if focus && !ui.memory(|memory| memory.has_focus(id)) {
        ui.memory_mut(|memory| memory.request_focus(id));
    }
    let response = ui.add_sized(
        [ui.available_width(), crate::theme::space::CONTROL],
        crate::theme::text_field(TextEdit::singleline(text).id(id)).desired_width(f32::INFINITY),
    );
    ui_probe::record(ui.ctx(), name, response.rect);
    if focus {
        response.request_focus();
        ui.ctx().request_repaint();
    }
    focus
        && (ui.is_sizing_pass()
            || !ui.memory(|memory| memory.has_focus(id) && memory.had_focus_last_frame(id)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_tls_lan_guard_requires_explicit_opt_in() {
        assert!(!url_requires_insecure_opt_in("https://notes.example.com"));
        assert!(!url_requires_insecure_opt_in("http://127.0.0.1:4193"));
        assert!(!url_requires_insecure_opt_in("http://localhost:4193"));
        assert!(url_requires_insecure_opt_in("http://192.0.2.10:4193"));
        assert!(!can_submit_server_url("http://192.0.2.10:4193", false));
        assert!(can_submit_server_url("http://192.0.2.10:4193", true));
        assert!(can_submit_server_url("https://notes.example.com", false));
    }
}
