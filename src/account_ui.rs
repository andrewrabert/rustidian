//! Settings -> Account & Server (`Page::Account`) per `USER_MANAGEMENT_UI.md` §3.
//!
//! Gracefully adapts across Mode 1 Local Embedded (`auth_mode == none`),
//! Mode 2 Local Daemon (`auth_mode == none`), and Mode 3 Remote Authenticated
//! servers (`oauth2-embedded` and `oauth2-external`).
//!
//! Security invariants:
//! - Secret buffers (passwords, newly minted PATs) are explicitly zeroized via
//!   `SecretString` on close/submit.
//! - Raw secrets are NEVER placed in any `ui_probe` identifier or metric.

use crate::{
    client_bridge::{AccountOverview, BridgeCommand, BridgeEvent, ClientBridge, ServerStatus},
    theme, ui_probe,
};
use chrono::{DateTime, Utc};
use eframe::egui::{self, Align, Layout, RichText, Stroke, TextEdit};
use rustidian_client::SecretString;
use rustidian_protocol::{
    AuthMode, ChangePasswordRequest, CreatePatRequest, OAuthClientKind, OAuthScope, ServerId,
    UpdateProfileRequest, VaultId,
};
use std::collections::BTreeSet;
use web_time::Instant;

/// Actions requested from `AccountUiState::show` back to `NotesApp`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccountAction {
    None,
    OpenServerSwitcher,
    SignIn(ServerId),
    SignOut(ServerId),
}

/// Zeroize a mutable `String` in memory without unsafe code by transferring its
/// buffer into `SecretString` (which implements `ZeroizeOnDrop`).
pub fn zeroize_string(buf: &mut String) {
    if !buf.is_empty() {
        drop(SecretString::new(std::mem::take(buf)));
    } else {
        buf.clear();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PatExpiryPreset {
    Days30,
    Days90,
    Year1,
    Never,
    Custom,
}

impl PatExpiryPreset {
    fn label(self) -> &'static str {
        match self {
            Self::Days30 => "30 days",
            Self::Days90 => "90 days",
            Self::Year1 => "1 year",
            Self::Never => "No expiration",
            Self::Custom => "Custom days",
        }
    }
}

pub struct AccountUiState {
    pub target_server_id: Option<ServerId>,
    loaded_server_id: Option<ServerId>,
    pub loading: bool,
    pub overview: Option<AccountOverview>,
    pub error: Option<String>,
    pub notice: Option<String>,

    // Profile form
    display_name: String,
    email: String,
    profile_saving: bool,

    // Change Password modal (zeroized on close)
    password_open: bool,
    password_current: String,
    password_new: String,
    password_confirm: String,
    password_revoke_others: bool,
    password_saving: bool,
    password_error: Option<String>,

    // Sessions
    revoking_session: Option<String>,
    revoking_others: bool,
    confirm_revoke_others: bool,

    // Personal Access Tokens
    pat_create_open: bool,
    pat_name: String,
    pat_scopes: BTreeSet<OAuthScope>,
    pat_all_vaults: bool,
    pat_selected_vaults: BTreeSet<VaultId>,
    pat_expiry: PatExpiryPreset,
    pat_custom_days: String,
    pat_creating: bool,
    pat_error: Option<String>,
    pat_secret_once: Option<String>,
    pat_copied_at: Option<Instant>,
    confirm_revoke_pat: Option<(String, String)>,
    revoking_pat: Option<String>,

    // OAuth Consents
    confirm_revoke_consent: Option<(String, String)>,
    revoking_consent: Option<String>,
}

impl Default for AccountUiState {
    fn default() -> Self {
        Self {
            target_server_id: None,
            loaded_server_id: None,
            loading: false,
            overview: None,
            error: None,
            notice: None,
            display_name: String::new(),
            email: String::new(),
            profile_saving: false,
            password_open: false,
            password_current: String::new(),
            password_new: String::new(),
            password_confirm: String::new(),
            password_revoke_others: true,
            password_saving: false,
            password_error: None,
            revoking_session: None,
            revoking_others: false,
            confirm_revoke_others: false,
            pat_create_open: false,
            pat_name: String::new(),
            pat_scopes: BTreeSet::new(),
            pat_all_vaults: true,
            pat_selected_vaults: BTreeSet::new(),
            pat_expiry: PatExpiryPreset::Days90,
            pat_custom_days: "30".into(),
            pat_creating: false,
            pat_error: None,
            pat_secret_once: None,
            pat_copied_at: None,
            confirm_revoke_pat: None,
            revoking_pat: None,
            confirm_revoke_consent: None,
            revoking_consent: None,
        }
    }
}

impl AccountUiState {
    /// Zeroizes all transient secrets and resets cached account data (called on sign-out/close).
    pub fn clear_secrets(&mut self) {
        zeroize_string(&mut self.password_current);
        zeroize_string(&mut self.password_new);
        zeroize_string(&mut self.password_confirm);
        if let Some(mut secret) = self.pat_secret_once.take() {
            zeroize_string(&mut secret);
        }
        self.password_open = false;
        self.password_saving = false;
        self.password_error = None;
        self.pat_copied_at = None;
    }

    pub fn reset(&mut self) {
        self.clear_secrets();
        self.loaded_server_id = None;
        self.loading = false;
        self.overview = None;
        self.error = None;
        self.notice = None;
        self.profile_saving = false;
        self.pat_create_open = false;
        self.confirm_revoke_others = false;
        self.confirm_revoke_pat = None;
        self.confirm_revoke_consent = None;
    }

    pub fn set_target_server(&mut self, server_id: Option<ServerId>) {
        if self.target_server_id != server_id {
            self.reset();
            self.target_server_id = server_id;
        }
    }

    pub fn handle_event(&mut self, event: &BridgeEvent) {
        match event {
            BridgeEvent::AccountOverviewLoaded {
                server_id, result, ..
            } if self.loaded_server_id.as_ref() == Some(server_id)
                || self.target_server_id.as_ref() == Some(server_id) =>
            {
                self.loading = false;
                match result {
                    Ok(overview) => {
                        self.display_name.clone_from(&overview.profile.display_name);
                        self.email = overview.profile.email.clone().unwrap_or_default();
                        self.overview = Some(overview.clone());
                        self.error = None;
                    }
                    Err(err) => {
                        self.error = Some(err.message.clone());
                    }
                }
            }
            BridgeEvent::MyProfileUpdated { result, .. } => {
                self.profile_saving = false;
                match result {
                    Ok(profile) => {
                        self.display_name.clone_from(&profile.display_name);
                        self.email = profile.email.clone().unwrap_or_default();
                        if let Some(ov) = self.overview.as_mut() {
                            ov.profile = profile.clone();
                        }
                        self.notice = Some("Profile updated.".into());
                        self.error = None;
                    }
                    Err(err) => {
                        self.error = Some(err.message.clone());
                    }
                }
            }
            BridgeEvent::MyPasswordChanged { result, .. } => {
                self.password_saving = false;
                match result {
                    Ok(()) => {
                        self.clear_secrets();
                        self.notice = Some("Password updated.".into());
                        self.loaded_server_id = None; // refresh sessions
                    }
                    Err(err) => {
                        self.password_error = Some(err.message.clone());
                    }
                }
            }
            BridgeEvent::MySessionRevoked {
                session_id, result, ..
            } => {
                self.revoking_session = None;
                match result {
                    Ok(()) => {
                        if let Some(ov) = self.overview.as_mut() {
                            ov.sessions.retain(|s| &s.id != session_id);
                        }
                        self.notice = Some("Session revoked.".into());
                    }
                    Err(err) => self.error = Some(err.message.clone()),
                }
            }
            BridgeEvent::OtherSessionsRevoked { result, .. } => {
                self.revoking_others = false;
                match result {
                    Ok(count) => {
                        if let Some(ov) = self.overview.as_mut() {
                            ov.sessions.retain(|s| s.current);
                        }
                        self.notice = Some(format!("Signed out {count} other session(s)."));
                    }
                    Err(err) => self.error = Some(err.message.clone()),
                }
            }
            BridgeEvent::MyTokenCreated { result, .. } => {
                self.pat_creating = false;
                match result {
                    Ok(resp) => {
                        if let Some(ov) = self.overview.as_mut() {
                            ov.tokens.insert(0, resp.summary.clone());
                        }
                        self.pat_create_open = false;
                        self.pat_name.clear();
                        self.pat_error = None;
                        self.pat_secret_once = Some(resp.token.clone());
                        self.pat_copied_at = None;
                    }
                    Err(err) => {
                        self.pat_error = Some(err.message.clone());
                    }
                }
            }
            BridgeEvent::MyTokenRevoked {
                token_id, result, ..
            } => {
                self.revoking_pat = None;
                match result {
                    Ok(()) => {
                        if let Some(ov) = self.overview.as_mut() {
                            ov.tokens.retain(|t| &t.id != token_id);
                        }
                        self.notice = Some("Personal access token revoked.".into());
                    }
                    Err(err) => self.error = Some(err.message.clone()),
                }
            }
            BridgeEvent::MyConsentRevoked {
                client_id, result, ..
            } => {
                self.revoking_consent = None;
                match result {
                    Ok(()) => {
                        if let Some(ov) = self.overview.as_mut() {
                            ov.consents.retain(|c| &c.client_id != client_id);
                        }
                        self.notice = Some("Application access revoked.".into());
                    }
                    Err(err) => self.error = Some(err.message.clone()),
                }
            }
            BridgeEvent::AuthSignedOut { server_id, .. }
                if self.loaded_server_id.as_ref() == Some(server_id)
                    || self.target_server_id.as_ref() == Some(server_id) =>
            {
                self.reset();
            }
            _ => {}
        }
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
    ) -> AccountAction {
        let mut action = AccountAction::None;
        let narrow = ui.available_width() < 520.0;

        // Resolve which server this page describes (active remote vault's server, or explicit target).
        let server_id = self
            .target_server_id
            .clone()
            .or_else(|| bridge.active_remote().map(|a| a.server_id.clone()));

        let Some(server_id) = server_id else {
            // Mode 1: Local Embedded (`auth_mode == AuthMode::None`).
            self.show_local_embedded_card(ui, ctx, &mut action);
            return action;
        };

        let Some(entry) = bridge.server_entry(&server_id).cloned() else {
            self.show_local_embedded_card(ui, ctx, &mut action);
            return action;
        };

        let auth_mode = entry
            .capabilities
            .as_ref()
            .map(|c| c.auth_mode)
            .or(entry.profile.auth_mode)
            .unwrap_or(AuthMode::None);

        let is_authenticated = auth_mode != AuthMode::None
            && entry.status == ServerStatus::Connected
            && entry.principal.is_some();

        // Server Overview Card
        self.show_server_overview_card(
            ui,
            ctx,
            bridge,
            &entry,
            auth_mode,
            is_authenticated,
            narrow,
            &mut action,
        );

        if auth_mode == AuthMode::None {
            ui.add_space(theme::space::M);
            ui.weak("Authentication is disabled on this local daemon.");
            return action;
        }

        if !is_authenticated {
            return action;
        }

        // Lazily load `/v1/me/*` overview when viewing an authenticated server.
        if self.loaded_server_id.as_ref() != Some(&server_id) && !self.loading {
            self.loaded_server_id = Some(server_id.clone());
            self.loading = true;
            self.error = None;
            bridge.send(BridgeCommand::LoadAccountOverview {
                server_id: server_id.clone(),
            });
        }

        if let Some(notice) = &self.notice {
            ui.add_space(theme::space::S);
            ui.label(RichText::new(notice).color(theme::accent(ui)));
        }
        if let Some(err) = &self.error {
            ui.add_space(theme::space::S);
            ui.colored_label(ui.visuals().error_fg_color, err);
        }

        if self.loading && self.overview.is_none() {
            ui.add_space(theme::space::M);
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(theme::space::ICON_SM));
                ui.weak("Loading account details…");
            });
            return action;
        }

        let Some(overview) = self.overview.clone() else {
            return action;
        };

        let can_write_profile = overview.profile.scopes.is_empty()
            || overview.profile.scopes.contains(&OAuthScope::ProfileWrite);

        // --- Section: My Profile ---
        ui.add_space(theme::space::XL);
        ui.strong("My Profile");
        ui.add_space(theme::space::S);
        self.show_profile_section(
            ui,
            ctx,
            bridge,
            &server_id,
            &overview,
            auth_mode,
            &entry,
            can_write_profile,
            narrow,
        );

        // --- Section: Active Sessions ---
        ui.add_space(theme::space::XL);
        self.show_sessions_section(ui, ctx, bridge, &server_id, &overview, can_write_profile);

        // --- Section: Personal Access Tokens ---
        ui.add_space(theme::space::XL);
        self.show_tokens_section(
            ui,
            ctx,
            bridge,
            &server_id,
            &overview,
            &entry,
            can_write_profile,
        );

        // --- Section: Connected OAuth Applications ---
        ui.add_space(theme::space::XL);
        self.show_consents_section(ui, ctx, bridge, &server_id, &overview, can_write_profile);

        // --- Nested Modals ---
        self.show_change_password_modal(ctx, bridge, &server_id);
        self.show_create_pat_modal(ctx, bridge, &server_id, &overview, &entry);
        self.show_pat_secret_modal(ctx);
        self.show_confirm_modals(ctx, bridge, &server_id, &overview);

        action
    }

    fn show_local_embedded_card(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        action: &mut AccountAction,
    ) {
        ui.strong("Server");
        ui.add_space(theme::space::S);
        let card = egui::Frame::new()
            .fill(ui.visuals().faint_bg_color)
            .corner_radius(theme::radius::CARD)
            .inner_margin(theme::space::margin(theme::space::L, theme::space::L))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(RichText::new("Local Embedded").strong());
                ui.add_space(theme::space::XS);
                ui.weak("Zero network · Notes are stored directly in your local folder.");
                ui.add_space(theme::space::M);
                let switch_btn =
                    theme::button(ui, "Connect to a remote server…", theme::Kind::Outline);
                ui_probe::record(ctx, "account-switch-server", switch_btn.rect);
                if switch_btn.clicked() {
                    *action = AccountAction::OpenServerSwitcher;
                }
            });
        ui_probe::record(ctx, "account-server-card", card.response.rect);
    }

    #[allow(clippy::too_many_arguments)]
    fn show_server_overview_card(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
        entry: &crate::client_bridge::ServerEntryState,
        auth_mode: AuthMode,
        is_authenticated: bool,
        narrow: bool,
        action: &mut AccountAction,
    ) {
        ui.strong("Server");
        ui.add_space(theme::space::S);
        let card = egui::Frame::new()
            .fill(ui.visuals().faint_bg_color)
            .corner_radius(theme::radius::CARD)
            .inner_margin(theme::space::margin(theme::space::L, theme::space::L))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&entry.profile.name).strong());
                    status_badge(ui, &entry.status);
                });
                ui.add_space(theme::space::XS);
                let version = entry
                    .capabilities
                    .as_ref()
                    .map(|c| format!("v{}", c.version))
                    .unwrap_or_else(|| "version unknown".into());
                let topology = if entry.profile.url.starts_with("unix://") {
                    "Local Daemon (UDS)"
                } else if entry.profile.url.starts_with("https://") {
                    "Remote HTTPS"
                } else if entry.profile.url.contains("127.0.0.1")
                    || entry.profile.url.contains("localhost")
                    || entry.profile.url.contains("[::1]")
                {
                    "Local Daemon (HTTP)"
                } else {
                    "Remote HTTP (LAN)"
                };
                ui.weak(format!("{} · {topology} · {version}", entry.profile.url));

                let sse_label = if bridge.remote_sse_connected() {
                    "SSE live"
                } else if bridge.is_remote_active() {
                    "SSE reconnecting…"
                } else {
                    "SSE idle"
                };
                let rtt = entry
                    .health_rtt_ms
                    .map(|ms| format!(" · RTT {ms} ms"))
                    .unwrap_or_default();
                ui.weak(format!(
                    "Auth: {} · {sse_label}{rtt}",
                    auth_mode_label(auth_mode)
                ));
                ui.weak(format!("Credentials: {}", bridge.credential_store_label()));
                ui.add_space(theme::space::M);

                let render_buttons = |ui: &mut egui::Ui, action: &mut AccountAction| {
                    let switch_btn = theme::button(ui, "Switch server…", theme::Kind::Outline);
                    ui_probe::record(ctx, "account-switch-server", switch_btn.rect);
                    if switch_btn.clicked() {
                        *action = AccountAction::OpenServerSwitcher;
                    }
                    if auth_mode != AuthMode::None {
                        if is_authenticated {
                            let signout = theme::button(ui, "Sign out", theme::Kind::Outline);
                            ui_probe::record(ctx, "account-sign-out", signout.rect);
                            if signout.clicked() {
                                *action = AccountAction::SignOut(entry.profile.id.clone());
                            }
                        } else {
                            let signin = theme::button(ui, "Sign in…", theme::Kind::Primary);
                            if signin.clicked() {
                                *action = AccountAction::SignIn(entry.profile.id.clone());
                            }
                        }
                    }
                };
                if narrow {
                    ui.vertical(|ui| render_buttons(ui, action));
                } else {
                    ui.horizontal_wrapped(|ui| render_buttons(ui, action));
                }
            });
        ui_probe::record(ctx, "account-server-card", card.response.rect);
    }

    #[allow(clippy::too_many_arguments)]
    fn show_profile_section(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
        overview: &AccountOverview,
        auth_mode: AuthMode,
        entry: &crate::client_bridge::ServerEntryState,
        can_write_profile: bool,
        narrow: bool,
    ) {
        let dirty = self.display_name.trim() != overview.profile.display_name
            || self.email.trim() != overview.profile.email.as_deref().unwrap_or("");
        let valid_name =
            !self.display_name.trim().is_empty() && self.display_name.trim().len() <= 128;
        let valid_email = self.email.trim().is_empty() || self.email.trim().contains('@');

        crate::app::settings_ui::group(ui, |ui| {
            ui.add_space(theme::space::M);
            ui.horizontal_wrapped(|ui| {
                ui.label("Username");
                ui.strong(&overview.profile.username);
                let role_pill = role_badge(ui, overview.profile.role.as_str());
                ui_probe::record(ctx, "account-profile-role", role_pill);
            });
            ui.add_space(theme::space::M);
            ui.separator();

            ui.add_space(theme::space::M);
            ui.label("Display name");
            ui.add_space(theme::space::XS);
            let name_resp = ui
                .add_enabled_ui(can_write_profile && !self.profile_saving, |ui| {
                    ui.add(theme::text_field(
                        TextEdit::singleline(&mut self.display_name)
                            .id_salt("account-profile-display-name")
                            .desired_width(if narrow { f32::INFINITY } else { 280.0 }),
                    ))
                })
                .inner
                .on_disabled_hover_text("Requires profile:write scope");
            ui_probe::record(ctx, "account-profile-display-name", name_resp.rect);

            ui.add_space(theme::space::M);
            ui.label("Email");
            ui.add_space(theme::space::XS);
            let email_resp = ui
                .add_enabled_ui(can_write_profile && !self.profile_saving, |ui| {
                    ui.add(theme::text_field(
                        TextEdit::singleline(&mut self.email)
                            .id_salt("account-profile-email")
                            .hint_text("optional@example.com")
                            .desired_width(if narrow { f32::INFINITY } else { 280.0 }),
                    ))
                })
                .inner
                .on_disabled_hover_text("Requires profile:write scope");
            ui_probe::record(ctx, "account-profile-email", email_resp.rect);

            ui.add_space(theme::space::M);
            ui.horizontal(|ui| {
                let save_enabled =
                    can_write_profile && !self.profile_saving && dirty && valid_name && valid_email;
                let save = ui
                    .add_enabled_ui(save_enabled, |ui| {
                        theme::button(ui, "Save", theme::Kind::Primary)
                    })
                    .inner;
                let save = if !can_write_profile {
                    save.on_disabled_hover_text("Requires profile:write scope")
                } else {
                    save
                };
                ui_probe::record(ctx, "account-profile-save", save.rect);
                if save.clicked() {
                    self.profile_saving = true;
                    bridge.send(BridgeCommand::UpdateMyProfile {
                        server_id: server_id.clone(),
                        patch: UpdateProfileRequest {
                            display_name: Some(self.display_name.trim().to_owned()),
                            email: Some(self.email.trim().to_owned()),
                        },
                    });
                }
                if self.profile_saving {
                    ui.add(egui::Spinner::new().size(theme::space::ICON_SM));
                }
            });
            ui.add_space(theme::space::M);
            ui.separator();

            // Password row: shown in oauth2-embedded, replaced by IdP notice in oauth2-external.
            ui.add_space(theme::space::M);
            if auth_mode == AuthMode::OAuth2Embedded {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Password");
                    ui.weak("Managed via built-in authentication");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let btn = ui
                            .add_enabled_ui(can_write_profile, |ui| {
                                theme::button(ui, "Change password…", theme::Kind::Outline)
                            })
                            .inner
                            .on_disabled_hover_text("Requires profile:write scope");
                        ui_probe::record(ctx, "account-password-open", btn.rect);
                        if btn.clicked() {
                            self.clear_secrets();
                            self.password_revoke_others = true;
                            self.password_open = true;
                        }
                    });
                });
            } else {
                let issuer = entry
                    .capabilities
                    .as_ref()
                    .and_then(|c| c.issuer.as_deref())
                    .unwrap_or("your identity provider");
                ui.horizontal_wrapped(|ui| {
                    ui.weak(format!(
                        "Password is managed by your identity provider ({issuer})."
                    ));
                    if issuer.starts_with("https://") {
                        ui.hyperlink_to("Open IdP", issuer);
                    }
                });
            }
            ui.add_space(theme::space::M);
        });
    }

    fn show_sessions_section(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        _bridge: &mut ClientBridge,
        _server_id: &ServerId,
        overview: &AccountOverview,
        can_write_profile: bool,
    ) {
        let other_count = overview.sessions.iter().filter(|s| !s.current).count();
        ui.horizontal(|ui| {
            ui.strong("Active Sessions");
            if other_count > 0 {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let btn = ui
                        .add_enabled_ui(can_write_profile && !self.revoking_others, |ui| {
                            theme::button(ui, "Sign out others", theme::Kind::Outline)
                        })
                        .inner
                        .on_disabled_hover_text("Requires profile:write scope");
                    ui_probe::record(ctx, "account-sessions-revoke-others", btn.rect);
                    if btn.clicked() {
                        self.confirm_revoke_others = true;
                    }
                });
            }
        });
        ui.add_space(theme::space::S);
        crate::app::settings_ui::group(ui, |ui| {
            if overview.sessions.is_empty() {
                ui.add_space(theme::space::M);
                ui.weak("No active sessions reported.");
                ui.add_space(theme::space::M);
                return;
            }
            let mut sorted = overview.sessions.clone();
            sorted.sort_by(|a, b| {
                b.current
                    .cmp(&a.current)
                    .then_with(|| b.last_seen_at.cmp(&a.last_seen_at))
            });
            for (idx, session) in sorted.iter().enumerate() {
                if idx > 0 {
                    ui.separator();
                }
                ui.add_space(theme::space::M);
                let row = ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = theme::space::XS;
                        ui.horizontal_wrapped(|ui| {
                            let name = session
                                .client_name
                                .as_deref()
                                .or(session.user_agent.as_deref())
                                .unwrap_or("Session");
                            ui.strong(name);
                            if session.current {
                                role_badge(ui, "Current session");
                            }
                        });
                        let ip = session.ip_address.as_deref().unwrap_or("unknown IP");
                        ui.weak(format!(
                            "{ip} · Created {} · Last seen {}",
                            relative_time(session.created_at),
                            relative_time(session.last_seen_at)
                        ));
                    });
                    if !session.current {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let busy =
                                self.revoking_session.as_deref() == Some(session.id.as_str());
                            let btn = ui
                                .add_enabled_ui(can_write_profile && !busy, |ui| {
                                    theme::button(ui, "Revoke", theme::Kind::Outline)
                                })
                                .inner
                                .on_disabled_hover_text("Requires profile:write scope");
                            ui_probe::record(
                                ctx,
                                format!("account-session-revoke:{}", session.id),
                                btn.rect,
                            );
                            if btn.clicked() {
                                self.revoking_session = Some(session.id.clone());
                                _bridge.send(BridgeCommand::RevokeMySession {
                                    server_id: _server_id.clone(),
                                    session_id: session.id.clone(),
                                });
                            }
                        });
                    }
                });
                ui_probe::record(
                    ctx,
                    format!("account-session:{}", session.id),
                    row.response.rect,
                );
                ui.add_space(theme::space::M);
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn show_tokens_section(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        _bridge: &mut ClientBridge,
        _server_id: &ServerId,
        overview: &AccountOverview,
        _entry: &crate::client_bridge::ServerEntryState,
        can_write_profile: bool,
    ) {
        ui.horizontal(|ui| {
            ui.strong("Personal Access Tokens");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let create = ui
                    .add_enabled_ui(can_write_profile, |ui| {
                        theme::button(ui, "+ Create token…", theme::Kind::Outline)
                    })
                    .inner
                    .on_disabled_hover_text("Requires profile:write scope");
                ui_probe::record(ctx, "account-token-create", create.rect);
                if create.clicked() {
                    self.pat_name.clear();
                    self.pat_scopes = default_pat_scopes(&overview.profile.scopes);
                    self.pat_all_vaults = true;
                    self.pat_selected_vaults.clear();
                    self.pat_expiry = PatExpiryPreset::Days90;
                    self.pat_error = None;
                    self.pat_create_open = true;
                }
            });
        });
        ui.add_space(theme::space::S);
        crate::app::settings_ui::group(ui, |ui| {
            if overview.tokens.is_empty() {
                ui.add_space(theme::space::M);
                ui.weak("No personal access tokens yet.");
                ui.add_space(theme::space::M);
                return;
            }
            for (idx, token) in overview.tokens.iter().enumerate() {
                if idx > 0 {
                    ui.separator();
                }
                ui.add_space(theme::space::M);
                let row = ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = theme::space::XS;
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(&token.name);
                            ui.label(RichText::new(&token.prefix).monospace().small().weak());
                        });
                        let scopes: Vec<&str> = token.scopes.iter().map(|s| s.as_str()).collect();
                        let expiry = token
                            .expires_at
                            .map(|dt| format!("Expires {}", relative_time(dt)))
                            .unwrap_or_else(|| "No expiration".into());
                        let used = token
                            .last_used_at
                            .map(|dt| format!("Last used {}", relative_time(dt)))
                            .unwrap_or_else(|| "Never used".into());
                        ui.weak(format!("Scopes: {} · {expiry} · {used}", scopes.join(", ")));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let busy = self.revoking_pat.as_deref() == Some(token.id.as_str());
                        let btn = ui
                            .add_enabled_ui(can_write_profile && !busy, |ui| {
                                theme::button(ui, "Revoke", theme::Kind::Outline)
                            })
                            .inner
                            .on_disabled_hover_text("Requires profile:write scope");
                        ui_probe::record(
                            ctx,
                            format!("account-token-revoke:{}", token.id),
                            btn.rect,
                        );
                        if btn.clicked() {
                            self.confirm_revoke_pat = Some((token.id.clone(), token.name.clone()));
                        }
                    });
                });
                ui_probe::record(
                    ctx,
                    format!("account-token:{}", token.id),
                    row.response.rect,
                );
                ui.add_space(theme::space::M);
            }
        });
    }

    fn show_consents_section(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        _bridge: &mut ClientBridge,
        _server_id: &ServerId,
        overview: &AccountOverview,
        can_write_profile: bool,
    ) {
        ui.strong("Connected OAuth Applications");
        ui.add_space(theme::space::S);
        crate::app::settings_ui::group(ui, |ui| {
            if overview.consents.is_empty() {
                ui.add_space(theme::space::M);
                ui.weak("No connected OAuth applications.");
                ui.add_space(theme::space::M);
                return;
            }
            for (idx, consent) in overview.consents.iter().enumerate() {
                if idx > 0 {
                    ui.separator();
                }
                ui.add_space(theme::space::M);
                let row = ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = theme::space::XS;
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(&consent.client_name);
                            if let Some(kind) = consent.client_kind {
                                role_badge(ui, oauth_client_kind_label(kind));
                            }
                        });
                        let scopes: Vec<&str> = consent.scopes.iter().map(|s| s.as_str()).collect();
                        if !consent.resources.is_empty() {
                            ui.weak(format!("Resource: {}", consent.resources.join(", ")));
                        }
                        ui.weak(format!(
                            "Scopes: {} · Granted {}",
                            scopes.join(", "),
                            relative_time(consent.granted_at)
                        ));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let busy =
                            self.revoking_consent.as_deref() == Some(consent.client_id.as_str());
                        let btn = ui
                            .add_enabled_ui(can_write_profile && !busy, |ui| {
                                theme::button(ui, "Revoke", theme::Kind::Outline)
                            })
                            .inner
                            .on_disabled_hover_text("Requires profile:write scope");
                        ui_probe::record(
                            ctx,
                            format!("account-consent-revoke:{}", consent.client_id),
                            btn.rect,
                        );
                        if btn.clicked() {
                            self.confirm_revoke_consent =
                                Some((consent.client_id.clone(), consent.client_name.clone()));
                        }
                    });
                });
                ui_probe::record(
                    ctx,
                    format!("account-consent:{}", consent.client_id),
                    row.response.rect,
                );
                ui.add_space(theme::space::M);
            }
        });
    }

    fn show_change_password_modal(
        &mut self,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
    ) {
        if !self.password_open {
            return;
        }
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("account-password-modal"))
            .frame(theme::dialog_frame(ctx));
        let resp = modal.show(ctx, |ui| {
            theme::dialog_style(ui);
            ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 440.0));
            close |= theme::dialog_header(ui, "Change password", "Close").clicked();
            ui.label("Current password");
            let cur = ui.add(theme::text_field(
                TextEdit::singleline(&mut self.password_current)
                    .password(true)
                    .desired_width(f32::INFINITY),
            ));
            ui_probe::record(ctx, "account-password-current", cur.rect);

            ui.label("New password (min 12 characters)");
            let new_pw = ui.add(theme::text_field(
                TextEdit::singleline(&mut self.password_new)
                    .password(true)
                    .desired_width(f32::INFINITY),
            ));
            ui_probe::record(ctx, "account-password-new", new_pw.rect);

            ui.label("Confirm new password");
            let confirm = ui.add(theme::text_field(
                TextEdit::singleline(&mut self.password_confirm)
                    .password(true)
                    .desired_width(f32::INFINITY),
            ));
            ui_probe::record(ctx, "account-password-confirm", confirm.rect);

            ui.checkbox(
                &mut self.password_revoke_others,
                "Sign out all other sessions",
            );

            if let Some(err) = &self.password_error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }

            let valid = !self.password_current.is_empty()
                && self.password_new.len() >= 12
                && self.password_new == self.password_confirm;

            ui.add_space(theme::space::S);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let submit = ui
                        .add_enabled_ui(valid && !self.password_saving, |ui| {
                            theme::button(ui, "Update password", theme::Kind::Primary)
                        })
                        .inner;
                    ui_probe::record(ctx, "account-password-submit", submit.rect);
                    let cancel = theme::button(ui, "Cancel", theme::Kind::Outline);
                    if submit.clicked() {
                        self.password_saving = true;
                        self.password_error = None;
                        bridge.send(BridgeCommand::ChangeMyPassword {
                            server_id: server_id.clone(),
                            request: ChangePasswordRequest {
                                current_password: self.password_current.clone(),
                                new_password: self.password_new.clone(),
                                revoke_other_sessions: self.password_revoke_others,
                            },
                        });
                    }
                    if cancel.clicked() {
                        close = true;
                    }
                });
            });
        });
        if close || resp.should_close() {
            self.clear_secrets();
        }
    }

    fn show_create_pat_modal(
        &mut self,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
        overview: &AccountOverview,
        entry: &crate::client_bridge::ServerEntryState,
    ) {
        if !self.pat_create_open {
            return;
        }
        let mut close = false;
        let allowed_scopes = allowed_pat_scopes(&overview.profile.scopes, overview.profile.role);
        let modal = egui::Modal::new(egui::Id::unique("account-pat-create-modal"))
            .frame(theme::dialog_frame(ctx));
        let resp = modal.show(ctx, |ui| {
            theme::dialog_style(ui);
            ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 480.0));
            close |= theme::dialog_header(ui, "Create personal access token", "Close").clicked();

            egui::ScrollArea::vertical()
                .max_height((ctx.content_rect().height() - 220.0).clamp(160.0, 420.0))
                .show(ui, |ui| {
                    ui.label("Token name");
                    let name_resp = ui.add(theme::text_field(
                        TextEdit::singleline(&mut self.pat_name)
                            .hint_text("Workstation CLI")
                            .desired_width(f32::INFINITY),
                    ));
                    ui_probe::record(ctx, "account-token-name", name_resp.rect);

                    ui.add_space(theme::space::S);
                    ui.label(RichText::new("Scopes").strong());
                    for scope in &allowed_scopes {
                        let mut checked = self.pat_scopes.contains(scope);
                        let cb = ui.checkbox(&mut checked, scope.as_str());
                        ui_probe::record(
                            ctx,
                            format!("account-token-scope:{}", scope.as_str()),
                            cb.rect,
                        );
                        if cb.changed() {
                            if checked {
                                self.pat_scopes.insert(*scope);
                            } else {
                                self.pat_scopes.remove(scope);
                            }
                        }
                    }

                    ui.add_space(theme::space::S);
                    ui.label(RichText::new("Vault access").strong());
                    ui.radio_value(&mut self.pat_all_vaults, true, "All accessible vaults");
                    ui.radio_value(&mut self.pat_all_vaults, false, "Selected vaults only");
                    if !self.pat_all_vaults {
                        for v in &entry.vaults {
                            let mut checked = self.pat_selected_vaults.contains(&v.id);
                            if ui.checkbox(&mut checked, &v.name).changed() {
                                if checked {
                                    self.pat_selected_vaults.insert(v.id.clone());
                                } else {
                                    self.pat_selected_vaults.remove(&v.id);
                                }
                            }
                        }
                    }

                    ui.add_space(theme::space::S);
                    ui.label(RichText::new("Expiration").strong());
                    egui::ComboBox::from_id_salt("account-pat-expiry")
                        .icon(theme::combo_chevron)
                        .selected_text(self.pat_expiry.label())
                        .show_ui(ui, |ui| {
                            theme::menu_style(ui);
                            for preset in [
                                PatExpiryPreset::Days30,
                                PatExpiryPreset::Days90,
                                PatExpiryPreset::Year1,
                                PatExpiryPreset::Never,
                                PatExpiryPreset::Custom,
                            ] {
                                ui.selectable_value(&mut self.pat_expiry, preset, preset.label());
                            }
                        });
                    if self.pat_expiry == PatExpiryPreset::Custom {
                        ui.add(theme::text_field(
                            TextEdit::singleline(&mut self.pat_custom_days).hint_text("1–3650"),
                        ));
                    }
                });

            if let Some(err) = &self.pat_error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }

            let name_ok = !self.pat_name.trim().is_empty() && self.pat_name.trim().len() <= 128;
            let scopes_ok = !self.pat_scopes.is_empty();
            let custom_days = self
                .pat_custom_days
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|d| (1..=3650).contains(d));
            let expiry_ok = self.pat_expiry != PatExpiryPreset::Custom || custom_days.is_some();

            ui.add_space(theme::space::S);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let submit = ui
                        .add_enabled_ui(
                            name_ok && scopes_ok && expiry_ok && !self.pat_creating,
                            |ui| theme::button(ui, "Create token", theme::Kind::Primary),
                        )
                        .inner;
                    ui_probe::record(ctx, "account-token-submit", submit.rect);
                    let cancel = theme::button(ui, "Cancel", theme::Kind::Outline);
                    if submit.clicked() {
                        self.pat_creating = true;
                        self.pat_error = None;
                        let expires_in_days = match self.pat_expiry {
                            PatExpiryPreset::Days30 => Some(30),
                            PatExpiryPreset::Days90 => Some(90),
                            PatExpiryPreset::Year1 => Some(365),
                            PatExpiryPreset::Never => None,
                            PatExpiryPreset::Custom => custom_days,
                        };
                        let vault_ids = if self.pat_all_vaults {
                            None
                        } else {
                            Some(self.pat_selected_vaults.iter().cloned().collect())
                        };
                        bridge.send(BridgeCommand::CreateMyToken {
                            server_id: server_id.clone(),
                            request: CreatePatRequest {
                                name: self.pat_name.trim().to_owned(),
                                scopes: self.pat_scopes.iter().copied().collect(),
                                vault_ids,
                                expires_in_days,
                            },
                        });
                    }
                    if cancel.clicked() {
                        close = true;
                    }
                });
            });
        });
        if close || resp.should_close() {
            self.pat_create_open = false;
            self.pat_error = None;
        }
    }

    fn show_pat_secret_modal(&mut self, ctx: &egui::Context) {
        let Some(secret) = self.pat_secret_once.clone() else {
            return;
        };
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("account-token-secret-modal"))
            .frame(theme::dialog_frame(ctx));
        let resp = modal.show(ctx, |ui| {
            theme::dialog_style(ui);
            ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 480.0));
            close |= theme::dialog_header(ui, "Personal access token created", "Close").clicked();
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "Copy this token now. You won't be able to see it again after closing this dialog.",
            );
            ui.add_space(theme::space::S);
            let mut display = secret.clone();
            ui.add(theme::text_field(
                TextEdit::singleline(&mut display)
                    .font(egui::FontId::monospace(13.0))
                    .interactive(false)
                    .desired_width(f32::INFINITY),
            ));
            ui.add_space(theme::space::M);
            ui.horizontal(|ui| {
                let copied = self
                    .pat_copied_at
                    .is_some_and(|t| t.elapsed().as_secs() < 2);
                let copy_btn = theme::button(
                    ui,
                    if copied { "Copied ✓" } else { "Copy token" },
                    theme::Kind::Outline,
                );
                ui_probe::record(ctx, "account-token-secret-copy", copy_btn.rect);
                if copy_btn.clicked() {
                    ctx.copy_text(secret.clone());
                    self.pat_copied_at = Some(Instant::now());
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let done = theme::button(ui, "Done", theme::Kind::Primary);
                    ui_probe::record(ctx, "account-token-secret-close", done.rect);
                    if done.clicked() {
                        close = true;
                    }
                });
            });
        });
        ui_probe::record(ctx, "account-token-secret", resp.response.rect);
        if close || resp.should_close() {
            if let Some(mut s) = self.pat_secret_once.take() {
                zeroize_string(&mut s);
            }
            self.pat_copied_at = None;
        }
    }

    fn show_confirm_modals(
        &mut self,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
        overview: &AccountOverview,
    ) {
        if self.confirm_revoke_others {
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("account-revoke-others-modal"))
                .frame(theme::dialog_frame(ctx));
            let resp = modal.show(ctx, |ui| {
                theme::dialog_style(ui);
                ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 420.0));
                close |= theme::dialog_header(ui, "Sign out other sessions?", "Close").clicked();
                ui.label("All other browser and device sessions will be signed out immediately.");
                let (submit, cancel) = theme::dialog_actions(ui, "Sign out others", true);
                if submit.clicked() {
                    let ids: Vec<String> = overview
                        .sessions
                        .iter()
                        .filter(|s| !s.current)
                        .map(|s| s.id.clone())
                        .collect();
                    self.revoking_others = true;
                    bridge.send(BridgeCommand::RevokeOtherSessions {
                        server_id: server_id.clone(),
                        session_ids: ids,
                    });
                    close = true;
                }
                if cancel.clicked() {
                    close = true;
                }
            });
            if close || resp.should_close() {
                self.confirm_revoke_others = false;
            }
        }

        if let Some((token_id, name)) = self.confirm_revoke_pat.clone() {
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("account-revoke-pat-modal"))
                .frame(theme::dialog_frame(ctx));
            let resp = modal.show(ctx, |ui| {
                theme::dialog_style(ui);
                ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 420.0));
                close |= theme::dialog_header(ui, "Revoke personal access token?", "Close").clicked();
                ui.label(format!(
                    "Revoke '{name}'? Any CLI or MCP integration using this token will immediately lose access."
                ));
                let (submit, cancel) = theme::dialog_actions(ui, "Revoke", true);
                if submit.clicked() {
                    self.revoking_pat = Some(token_id.clone());
                    bridge.send(BridgeCommand::RevokeMyToken {
                        server_id: server_id.clone(),
                        token_id: token_id.clone(),
                    });
                    close = true;
                }
                if cancel.clicked() {
                    close = true;
                }
            });
            if close || resp.should_close() {
                self.confirm_revoke_pat = None;
            }
        }

        if let Some((client_id, name)) = self.confirm_revoke_consent.clone() {
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("account-revoke-consent-modal"))
                .frame(theme::dialog_frame(ctx));
            let resp = modal.show(ctx, |ui| {
                theme::dialog_style(ui);
                ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 420.0));
                close |= theme::dialog_header(ui, "Revoke application access?", "Close").clicked();
                ui.label(format!(
                    "Revoke '{name}'? All active access and refresh tokens for this app will stop working immediately."
                ));
                let (submit, cancel) = theme::dialog_actions(ui, "Revoke", true);
                if submit.clicked() {
                    self.revoking_consent = Some(client_id.clone());
                    bridge.send(BridgeCommand::RevokeMyConsent {
                        server_id: server_id.clone(),
                        client_id: client_id.clone(),
                    });
                    close = true;
                }
                if cancel.clicked() {
                    close = true;
                }
            });
            if close || resp.should_close() {
                self.confirm_revoke_consent = None;
            }
        }
    }
}

pub(crate) fn auth_mode_label(mode: AuthMode) -> &'static str {
    match mode {
        AuthMode::None => "None",
        AuthMode::OAuth2Embedded => "OAuth 2.1 (Built-in)",
        AuthMode::OAuth2External => "OAuth 2.1 (External IdP)",
    }
}

pub(crate) fn oauth_client_kind_label(kind: OAuthClientKind) -> &'static str {
    match kind {
        OAuthClientKind::Dcr => "DCR",
        OAuthClientKind::Cimd => "CIMD",
        OAuthClientKind::Static => "Static",
    }
}

pub(crate) fn role_badge(ui: &mut egui::Ui, text: &str) -> egui::Rect {
    let frame = egui::Frame::new()
        .fill(ui.visuals().selection.bg_fill)
        .corner_radius(theme::radius::ROW)
        .inner_margin(theme::space::margin(theme::space::S, theme::space::XXS))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).strong());
        });
    frame.response.rect
}

pub(crate) fn status_badge(ui: &mut egui::Ui, status: &ServerStatus) -> egui::Rect {
    let (label, color) = match status {
        ServerStatus::Connected => ("Connected", theme::accent(ui)),
        ServerStatus::Reconnecting => ("Reconnecting…", ui.visuals().warn_fg_color),
        ServerStatus::SignedOut => ("Signed out", ui.visuals().weak_text_color()),
        ServerStatus::AuthRequired => ("Auth required", ui.visuals().warn_fg_color),
        ServerStatus::Offline(_) => ("Offline", ui.visuals().error_fg_color),
    };
    let frame = egui::Frame::new()
        .fill(ui.visuals().window_fill)
        .stroke(Stroke::new(theme::space::HAIRLINE, color))
        .corner_radius(theme::radius::ROW)
        .inner_margin(theme::space::margin(theme::space::S, theme::space::XXS))
        .show(ui, |ui| {
            ui.label(RichText::new(label).size(11.0).color(color));
        });
    frame.response.rect
}

pub(crate) fn relative_time(dt: DateTime<Utc>) -> String {
    let delta = Utc::now().signed_duration_since(dt);
    let secs = delta.num_seconds();
    if secs < 0 {
        let future = -secs;
        if future < 3600 {
            return format!("in {}m", (future / 60).max(1));
        }
        if future < 86_400 {
            return format!("in {}h", future / 3600);
        }
        return format!("in {}d", future / 86_400);
    }
    if secs < 60 {
        "just now".into()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

fn allowed_pat_scopes(
    caller_scopes: &[OAuthScope],
    role: rustidian_protocol::ServerRole,
) -> Vec<OAuthScope> {
    OAuthScope::ALL
        .iter()
        .copied()
        .filter(|scope| *scope != OAuthScope::OfflineAccess)
        .filter(|scope| {
            if matches!(scope, OAuthScope::AdminUsers | OAuthScope::AdminServer) && !role.is_admin()
            {
                return false;
            }
            caller_scopes.is_empty() || caller_scopes.contains(scope)
        })
        .collect()
}

fn default_pat_scopes(caller_scopes: &[OAuthScope]) -> BTreeSet<OAuthScope> {
    let preferred = [
        OAuthScope::VaultsRead,
        OAuthScope::NotesRead,
        OAuthScope::NotesWrite,
    ];
    preferred
        .into_iter()
        .filter(|s| caller_scopes.is_empty() || caller_scopes.contains(s))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zeroize_string_clears_secret_buffer() {
        let mut secret = "rstd_pat_super_secret_token_12345".to_owned();
        zeroize_string(&mut secret);
        assert!(secret.is_empty());
    }

    #[test]
    fn allowed_pat_scopes_excludes_offline_access_and_non_admin_scopes() {
        let member_scopes = allowed_pat_scopes(&[], rustidian_protocol::ServerRole::Member);
        assert!(!member_scopes.contains(&OAuthScope::OfflineAccess));
        assert!(!member_scopes.contains(&OAuthScope::AdminUsers));
        assert!(!member_scopes.contains(&OAuthScope::AdminServer));
        assert!(member_scopes.contains(&OAuthScope::NotesRead));

        let owner_scopes = allowed_pat_scopes(&[], rustidian_protocol::ServerRole::Owner);
        assert!(!owner_scopes.contains(&OAuthScope::OfflineAccess));
        assert!(owner_scopes.contains(&OAuthScope::AdminUsers));
        assert!(owner_scopes.contains(&OAuthScope::AdminServer));
    }
}
