//! Settings -> Users & Access (`Page::Users`, admin-only) per `USER_MANAGEMENT_UI.md` §4.
//!
//! Strictly gated on `bridge.can_admin()` (`auth_mode != AuthMode::None` and
//! caller role in `{Owner, Admin}` with `admin:users` or `admin:server`).
//!
//! All 5 sub-tabs:
//! 1. Users Directory & User Detail (`admin-tab:users`)
//! 2. Invitations (`admin-tab:invites`)
//! 3. OAuth Clients (`admin-tab:oauth-clients`)
//! 4. Audit Log (`admin-tab:audit-log`)
//! 5. Active Collab Sessions (`admin-tab:collab`, hidden when `!features.realtime_collab`)

use crate::{
    account_ui::{oauth_client_kind_label, relative_time, role_badge, zeroize_string},
    client_bridge::{BridgeCommand, BridgeEvent, ClientBridge},
    collab_ui::client_kind_label,
    theme, ui_probe,
};
use chrono::{Duration as ChronoDuration, Utc};
use eframe::egui::{self, Align, Layout, RichText, TextEdit};
use rustidian_client::{AdminCollabSessionFilter, UserListFilter};
use rustidian_protocol::{
    AdminCollabSessionDto, AdminCreateUserRequest, AdminInviteDto, AdminOAuthClientDto,
    AdminResetPasswordRequest, AdminUpdateUserRequest, AdminUserDto, AdminVaultGrantDto,
    AuditLogEntryDto, AuditLogFilter, AuditOutcome, AuthMode, CreateInviteRequest, InviteStatus,
    OAuthScope, ServerId, ServerRole, UserId, VaultId, VaultPermission,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};
use web_time::Instant;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub enum AdminTab {
    #[default]
    Users,
    Invites,
    OAuthClients,
    AuditLog,
    Collab,
}

impl AdminTab {
    fn label(self) -> &'static str {
        match self {
            Self::Users => "Users",
            Self::Invites => "Invitations",
            Self::OAuthClients => "OAuth Clients",
            Self::AuditLog => "Audit Log",
            Self::Collab => "Active Collab",
        }
    }

    fn probe(self) -> &'static str {
        match self {
            Self::Users => "admin-tab:users",
            Self::Invites => "admin-tab:invites",
            Self::OAuthClients => "admin-tab:oauth-clients",
            Self::AuditLog => "admin-tab:audit-log",
            Self::Collab => "admin-tab:collab",
        }
    }
}

/// Returns `true` when `target` is the sole active `Owner` in `users`.
/// Prevents demoting, suspending, or deleting the last active owner.
#[must_use]
pub fn is_last_active_owner(users: &[AdminUserDto], target: &AdminUserDto) -> bool {
    if target.role != ServerRole::Owner || target.disabled {
        return false;
    }
    let active_owners = users
        .iter()
        .filter(|u| u.role == ServerRole::Owner && !u.disabled)
        .count();
    active_owners <= 1
}

/// Validates a new username (`2..=64` chars, `[a-zA-Z0-9._-]`).
#[must_use]
pub fn is_valid_username(raw: &str) -> bool {
    let trimmed = raw.trim();
    (2..=64).contains(&trimmed.len())
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub struct AdminUiState {
    pub active_tab: AdminTab,
    loaded_server_id: Option<ServerId>,
    loaded_tabs: BTreeSet<u8>,
    pub notice: Option<String>,
    pub error: Option<String>,

    // --- Tab 1: Users ---
    pub users: Vec<AdminUserDto>,
    users_next_cursor: Option<String>,
    users_loading: bool,
    user_search: String,
    last_search_sent: String,
    search_debounce_at: Option<Instant>,
    role_filter: Option<ServerRole>,
    status_filter: Option<bool>,

    // Create User modal
    create_user_open: bool,
    create_username: String,
    create_display_name: String,
    create_email: String,
    create_role: ServerRole,
    create_password: String,
    create_external_subject: String,
    create_submitting: bool,
    create_error: Option<String>,

    // User Detail sub-view
    selected_user: Option<AdminUserDto>,
    selected_grants: Vec<AdminVaultGrantDto>,
    detail_loading: bool,
    detail_saving: bool,
    detail_display_name: String,
    detail_email: String,
    detail_role: ServerRole,
    detail_error: Option<String>,
    grant_busy: Option<VaultId>,

    // User Detail modals
    confirm_suspend: Option<(UserId, String, bool)>,
    reset_pw_modal: Option<(UserId, String)>,
    reset_pw_custom: String,
    reset_pw_revoke_sessions: bool,
    reset_pw_submitting: bool,
    temp_password_modal: Option<(String, u32)>,
    force_signout_modal: Option<(UserId, String)>,
    force_signout_oauth: bool,
    force_signout_submitting: bool,
    delete_user_modal: Option<(UserId, String)>,
    delete_user_input: String,
    delete_user_submitting: bool,

    // --- Tab 2: Invitations ---
    pub invites: Vec<AdminInviteDto>,
    invites_next_cursor: Option<String>,
    invites_loading: bool,
    create_invite_open: bool,
    invite_email: String,
    invite_role: ServerRole,
    invite_expiry_hours: u32,
    invite_grants: BTreeMap<VaultId, VaultPermission>,
    invite_submitting: bool,
    invite_error: Option<String>,
    invite_secret_modal: Option<(String, String)>,
    confirm_revoke_invite: Option<String>,

    // --- Tab 3: OAuth Clients ---
    pub oauth_clients: Vec<AdminOAuthClientDto>,
    oauth_clients_next_cursor: Option<String>,
    oauth_clients_loading: bool,
    oauth_client_search: String,
    confirm_revoke_client: Option<(String, String)>,

    // --- Tab 4: Audit Log ---
    pub audit_entries: Vec<AuditLogEntryDto>,
    audit_next_cursor: Option<String>,
    audit_loading: bool,
    audit_actor: String,
    audit_action: String,
    audit_vault: Option<VaultId>,
    audit_range_days: Option<i64>,
    audit_expanded: BTreeSet<String>,

    // --- Tab 5: Active Collab Sessions ---
    pub collab_sessions: Vec<AdminCollabSessionDto>,
    collab_next_cursor: Option<String>,
    collab_loading: bool,
    collab_filter_vault: Option<VaultId>,
    collab_filter_user: String,
    confirm_disconnect_session: Option<AdminCollabSessionDto>,
    disconnecting_session: bool,
}

impl Default for AdminUiState {
    fn default() -> Self {
        Self {
            active_tab: AdminTab::Users,
            loaded_server_id: None,
            loaded_tabs: BTreeSet::new(),
            notice: None,
            error: None,
            users: Vec::new(),
            users_next_cursor: None,
            users_loading: false,
            user_search: String::new(),
            last_search_sent: String::new(),
            search_debounce_at: None,
            role_filter: None,
            status_filter: None,
            create_user_open: false,
            create_username: String::new(),
            create_display_name: String::new(),
            create_email: String::new(),
            create_role: ServerRole::Member,
            create_password: String::new(),
            create_external_subject: String::new(),
            create_submitting: false,
            create_error: None,
            selected_user: None,
            selected_grants: Vec::new(),
            detail_loading: false,
            detail_saving: false,
            detail_display_name: String::new(),
            detail_email: String::new(),
            detail_role: ServerRole::Member,
            detail_error: None,
            grant_busy: None,
            confirm_suspend: None,
            reset_pw_modal: None,
            reset_pw_custom: String::new(),
            reset_pw_revoke_sessions: true,
            reset_pw_submitting: false,
            temp_password_modal: None,
            force_signout_modal: None,
            force_signout_oauth: true,
            force_signout_submitting: false,
            delete_user_modal: None,
            delete_user_input: String::new(),
            delete_user_submitting: false,
            invites: Vec::new(),
            invites_next_cursor: None,
            invites_loading: false,
            create_invite_open: false,
            invite_email: String::new(),
            invite_role: ServerRole::Member,
            invite_expiry_hours: 72,
            invite_grants: BTreeMap::new(),
            invite_submitting: false,
            invite_error: None,
            invite_secret_modal: None,
            confirm_revoke_invite: None,
            oauth_clients: Vec::new(),
            oauth_clients_next_cursor: None,
            oauth_clients_loading: false,
            oauth_client_search: String::new(),
            confirm_revoke_client: None,
            audit_entries: Vec::new(),
            audit_next_cursor: None,
            audit_loading: false,
            audit_actor: String::new(),
            audit_action: String::new(),
            audit_vault: None,
            audit_range_days: Some(7),
            audit_expanded: BTreeSet::new(),
            collab_sessions: Vec::new(),
            collab_next_cursor: None,
            collab_loading: false,
            collab_filter_vault: None,
            collab_filter_user: String::new(),
            confirm_disconnect_session: None,
            disconnecting_session: false,
        }
    }
}

impl AdminUiState {
    pub fn clear_secrets(&mut self) {
        zeroize_string(&mut self.create_password);
        zeroize_string(&mut self.reset_pw_custom);
        if let Some((mut pw, _)) = self.temp_password_modal.take() {
            zeroize_string(&mut pw);
        }
        if let Some((mut url, mut tok)) = self.invite_secret_modal.take() {
            zeroize_string(&mut url);
            zeroize_string(&mut tok);
        }
    }

    pub fn reset(&mut self) {
        self.clear_secrets();
        *self = Self::default();
    }

    pub fn handle_event(&mut self, event: &BridgeEvent) {
        match event {
            BridgeEvent::AuthSignedOut { server_id, .. }
                if self.loaded_server_id.as_ref() == Some(server_id) =>
            {
                self.reset();
            }
            BridgeEvent::AdminUsersListed { append, result, .. } => {
                self.users_loading = false;
                match result {
                    Ok(page) => {
                        if *append {
                            self.users.extend(page.items.iter().cloned());
                        } else {
                            self.users.clone_from(&page.items);
                        }
                        self.users_next_cursor.clone_from(&page.next_cursor);
                        self.error = None;
                    }
                    Err(err) => self.error = Some(err.message.clone()),
                }
            }
            BridgeEvent::AdminUserCreated { result, .. } => {
                self.create_submitting = false;
                match result {
                    Ok(resp) => {
                        self.users.insert(0, resp.user.clone());
                        zeroize_string(&mut self.create_password);
                        self.create_user_open = false;
                        self.create_username.clear();
                        self.create_display_name.clear();
                        self.create_email.clear();
                        self.create_external_subject.clear();
                        self.create_error = None;
                        if let Some(temp) = &resp.temporary_password {
                            self.temp_password_modal = Some((temp.clone(), 0));
                        }
                        self.notice = Some(format!("Created user @{}.", resp.user.username));
                    }
                    Err(err) => self.create_error = Some(err.message.clone()),
                }
            }
            BridgeEvent::AdminUserFetched { result, .. } => {
                self.detail_loading = false;
                match result {
                    Ok((user, grants)) => {
                        self.detail_display_name.clone_from(&user.display_name);
                        self.detail_email = user.email.clone().unwrap_or_default();
                        self.detail_role = user.role;
                        self.selected_user = Some(user.clone());
                        self.selected_grants.clone_from(grants);
                        self.detail_error = None;
                    }
                    Err(err) => self.detail_error = Some(err.message.clone()),
                }
            }
            BridgeEvent::AdminUserUpdated {
                user_id, result, ..
            } => {
                self.detail_saving = false;
                match result {
                    Ok(updated) => {
                        if let Some(slot) = self.users.iter_mut().find(|u| &u.id == user_id) {
                            *slot = updated.clone();
                        }
                        if self
                            .selected_user
                            .as_ref()
                            .is_some_and(|u| &u.id == user_id)
                        {
                            self.detail_display_name.clone_from(&updated.display_name);
                            self.detail_email = updated.email.clone().unwrap_or_default();
                            self.detail_role = updated.role;
                            self.selected_user = Some(updated.clone());
                        }
                        self.notice = Some(format!("Updated @{}.", updated.username));
                        self.detail_error = None;
                    }
                    Err(err) => self.detail_error = Some(err.message.clone()),
                }
            }
            BridgeEvent::AdminUserDeleted {
                user_id, result, ..
            } => {
                self.delete_user_submitting = false;
                match result {
                    Ok(()) => {
                        self.users.retain(|u| &u.id != user_id);
                        if self
                            .selected_user
                            .as_ref()
                            .is_some_and(|u| &u.id == user_id)
                        {
                            self.selected_user = None;
                            self.selected_grants.clear();
                        }
                        self.delete_user_modal = None;
                        self.delete_user_input.clear();
                        self.notice = Some("User deleted.".into());
                    }
                    Err(err) => self.detail_error = Some(err.message.clone()),
                }
            }
            BridgeEvent::AdminPasswordReset { result, .. } => {
                self.reset_pw_submitting = false;
                match result {
                    Ok(resp) => {
                        zeroize_string(&mut self.reset_pw_custom);
                        self.reset_pw_modal = None;
                        if let Some(temp) = &resp.temporary_password {
                            self.temp_password_modal = Some((temp.clone(), resp.sessions_revoked));
                        } else {
                            self.notice = Some(format!(
                                "Password reset ({} session(s) revoked).",
                                resp.sessions_revoked
                            ));
                        }
                    }
                    Err(err) => self.detail_error = Some(err.message.clone()),
                }
            }
            BridgeEvent::AdminUserSessionsRevoked { result, .. } => {
                self.force_signout_submitting = false;
                match result {
                    Ok(()) => {
                        self.force_signout_modal = None;
                        self.notice = Some("User sessions revoked.".into());
                    }
                    Err(err) => self.detail_error = Some(err.message.clone()),
                }
            }
            BridgeEvent::AdminVaultGrantSet {
                vault_id, result, ..
            } => {
                if self.grant_busy.as_ref() == Some(vault_id) {
                    self.grant_busy = None;
                }
                match result {
                    Ok(grant) => {
                        self.selected_grants.retain(|g| &g.vault_id != vault_id);
                        self.selected_grants.push(grant.clone());
                        self.detail_error = None;
                    }
                    Err(err) => self.detail_error = Some(err.message.clone()),
                }
            }
            BridgeEvent::AdminVaultGrantDeleted {
                vault_id, result, ..
            } => {
                if self.grant_busy.as_ref() == Some(vault_id) {
                    self.grant_busy = None;
                }
                match result {
                    Ok(()) => {
                        self.selected_grants.retain(|g| &g.vault_id != vault_id);
                        self.detail_error = None;
                    }
                    Err(err) => self.detail_error = Some(err.message.clone()),
                }
            }
            BridgeEvent::AdminInvitesListed { append, result, .. } => {
                self.invites_loading = false;
                match result {
                    Ok(page) => {
                        if *append {
                            self.invites.extend(page.items.iter().cloned());
                        } else {
                            self.invites.clone_from(&page.items);
                        }
                        self.invites_next_cursor.clone_from(&page.next_cursor);
                        self.error = None;
                    }
                    Err(err) => self.error = Some(err.message.clone()),
                }
            }
            BridgeEvent::AdminInviteCreated { result, .. } => {
                self.invite_submitting = false;
                match result {
                    Ok(resp) => {
                        self.invites.insert(0, resp.invite.clone());
                        self.create_invite_open = false;
                        self.invite_email.clear();
                        self.invite_grants.clear();
                        self.invite_error = None;
                        self.invite_secret_modal =
                            Some((resp.invite_url.clone(), resp.invite_token.clone()));
                    }
                    Err(err) => self.invite_error = Some(err.message.clone()),
                }
            }
            BridgeEvent::AdminInviteRevoked {
                invite_id, result, ..
            } => match result {
                Ok(()) => {
                    if let Some(inv) = self.invites.iter_mut().find(|i| &i.id == invite_id) {
                        inv.status = InviteStatus::Revoked;
                    }
                    self.notice = Some("Invitation revoked.".into());
                }
                Err(err) => self.error = Some(err.message.clone()),
            },
            BridgeEvent::AdminOAuthClientsListed { append, result, .. } => {
                self.oauth_clients_loading = false;
                match result {
                    Ok(page) => {
                        if *append {
                            self.oauth_clients.extend(page.items.iter().cloned());
                        } else {
                            self.oauth_clients.clone_from(&page.items);
                        }
                        self.oauth_clients_next_cursor.clone_from(&page.next_cursor);
                        self.error = None;
                    }
                    Err(err) => self.error = Some(err.message.clone()),
                }
            }
            BridgeEvent::AdminOAuthClientRevoked {
                client_id, result, ..
            } => match result {
                Ok(()) => {
                    self.oauth_clients.retain(|c| &c.client_id != client_id);
                    self.notice = Some("OAuth client revoked.".into());
                }
                Err(err) => self.error = Some(err.message.clone()),
            },
            BridgeEvent::AdminAuditLogListed { append, result, .. } => {
                self.audit_loading = false;
                match result {
                    Ok(page) => {
                        if *append {
                            self.audit_entries.extend(page.items.iter().cloned());
                        } else {
                            self.audit_entries.clone_from(&page.items);
                        }
                        self.audit_next_cursor.clone_from(&page.next_cursor);
                        self.error = None;
                    }
                    Err(err) => self.error = Some(err.message.clone()),
                }
            }
            BridgeEvent::AdminCollabSessionsListed { append, result, .. } => {
                self.collab_loading = false;
                match result {
                    Ok(page) => {
                        if *append {
                            self.collab_sessions.extend(page.items.iter().cloned());
                        } else {
                            self.collab_sessions.clone_from(&page.items);
                        }
                        self.collab_next_cursor.clone_from(&page.next_cursor);
                        self.error = None;
                    }
                    Err(err) => self.error = Some(err.message.clone()),
                }
            }
            BridgeEvent::AdminCollabSessionDisconnected {
                session_id, result, ..
            } => {
                self.disconnecting_session = false;
                match result {
                    Ok(()) => {
                        self.collab_sessions.retain(|s| &s.session_id != session_id);
                        self.confirm_disconnect_session = None;
                        self.notice = Some("Collaborative session disconnected.".into());
                    }
                    Err(err) => self.error = Some(err.message.clone()),
                }
            }
            _ => {}
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, bridge: &mut ClientBridge) {
        if !bridge.can_admin() {
            ui.weak("Administrator access is not available on this connection.");
            return;
        }
        let Some(active_remote) = bridge.active_remote() else {
            return;
        };
        let server_id = active_remote.server_id.clone();
        let Some(entry) = bridge.server_entry(&server_id).cloned() else {
            return;
        };

        if self.loaded_server_id.as_ref() != Some(&server_id) {
            self.reset();
            self.loaded_server_id = Some(server_id.clone());
        }

        let has_users_scope = bridge.has_scope(&server_id, OAuthScope::AdminUsers);
        let has_server_scope = bridge.has_scope(&server_id, OAuthScope::AdminServer);
        let has_realtime_collab = bridge.server_supports_realtime_collab(&server_id);
        let auth_mode = entry
            .capabilities
            .as_ref()
            .map(|c| c.auth_mode)
            .or(entry.profile.auth_mode)
            .unwrap_or(AuthMode::None);
        let caller_role = entry
            .principal
            .as_ref()
            .map_or(ServerRole::Admin, |p| p.role);

        // Build allowed tabs per capability & scope matrix (§4.1).
        let mut available_tabs = Vec::new();
        if has_users_scope {
            available_tabs.push(AdminTab::Users);
            available_tabs.push(AdminTab::Invites);
        }
        if has_server_scope {
            available_tabs.push(AdminTab::OAuthClients);
            available_tabs.push(AdminTab::AuditLog);
            if has_realtime_collab {
                available_tabs.push(AdminTab::Collab);
            }
        }
        if available_tabs.is_empty() {
            ui.weak("Your current token lacks admin:users and admin:server scopes.");
            return;
        }
        if !available_tabs.contains(&self.active_tab) {
            self.active_tab = available_tabs[0];
        }

        // Top sub-tab bar
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = theme::space::XS;
            for tab in &available_tabs {
                let selected = self.active_tab == *tab;
                let btn = ui.selectable_label(selected, tab.label());
                ui_probe::record(ctx, tab.probe(), btn.rect);
                if btn.clicked() {
                    self.active_tab = *tab;
                    self.selected_user = None;
                }
            }
        });
        ui.separator();

        if let Some(notice) = &self.notice {
            ui.label(RichText::new(notice).color(theme::accent(ui)));
        }
        if let Some(err) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, err);
        }

        // Lazily load current tab once per server.
        let tab_key = self.active_tab as u8;
        if !self.loaded_tabs.contains(&tab_key) {
            self.loaded_tabs.insert(tab_key);
            match self.active_tab {
                AdminTab::Users => self.fetch_users(bridge, &server_id, None),
                AdminTab::Invites => self.fetch_invites(bridge, &server_id, None),
                AdminTab::OAuthClients => self.fetch_oauth_clients(bridge, &server_id, None),
                AdminTab::AuditLog => self.fetch_audit_log(bridge, &server_id, None),
                AdminTab::Collab => self.fetch_collab_sessions(bridge, &server_id, None),
            }
        }

        let narrow = ui.available_width() < 520.0;
        match self.active_tab {
            AdminTab::Users => {
                if self.selected_user.is_some() {
                    self.show_user_detail(
                        ui,
                        ctx,
                        bridge,
                        &server_id,
                        &entry,
                        auth_mode,
                        caller_role,
                        narrow,
                    );
                } else {
                    self.show_users_directory(ui, ctx, bridge, &server_id, narrow);
                }
            }
            AdminTab::Invites => self.show_invites_tab(ui, ctx, bridge, &server_id, narrow),
            AdminTab::OAuthClients => {
                self.show_oauth_clients_tab(ui, ctx, bridge, &server_id, narrow)
            }
            AdminTab::AuditLog => {
                self.show_audit_log_tab(ui, ctx, bridge, &server_id, &entry, narrow)
            }
            AdminTab::Collab => {
                self.show_collab_sessions_tab(ui, ctx, bridge, &server_id, &entry, narrow)
            }
        }

        // Nested modals
        self.show_create_user_modal(ctx, bridge, &server_id, auth_mode, caller_role);
        self.show_user_detail_modals(ctx, bridge, &server_id);
        self.show_create_invite_modal(ctx, bridge, &server_id, &entry, caller_role);
        self.show_invite_secret_modal(ctx);
        self.show_revoke_modals(ctx, bridge, &server_id);
        self.show_disconnect_collab_modal(ctx, bridge, &server_id);
    }

    fn fetch_users(
        &mut self,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
        cursor: Option<String>,
    ) {
        self.users_loading = true;
        let q = self.user_search.trim();
        self.last_search_sent = q.to_owned();
        bridge.send(BridgeCommand::AdminListUsers {
            server_id: server_id.clone(),
            filter: UserListFilter {
                q: (!q.is_empty()).then(|| q.to_owned()),
                role: self.role_filter,
                disabled: self.status_filter,
            },
            cursor,
            limit: Some(50),
        });
    }

    fn fetch_invites(
        &mut self,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
        cursor: Option<String>,
    ) {
        self.invites_loading = true;
        bridge.send(BridgeCommand::AdminListInvites {
            server_id: server_id.clone(),
            status: None,
            cursor,
            limit: Some(50),
        });
    }

    fn fetch_oauth_clients(
        &mut self,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
        cursor: Option<String>,
    ) {
        self.oauth_clients_loading = true;
        bridge.send(BridgeCommand::AdminListOAuthClients {
            server_id: server_id.clone(),
            cursor,
            limit: Some(50),
        });
    }

    fn fetch_audit_log(
        &mut self,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
        cursor: Option<String>,
    ) {
        self.audit_loading = true;
        let actor = self.audit_actor.trim();
        let action = self.audit_action.trim();
        let since = self
            .audit_range_days
            .map(|days| Utc::now() - ChronoDuration::days(days));
        bridge.send(BridgeCommand::AdminListAuditLog {
            server_id: server_id.clone(),
            filter: AuditLogFilter {
                actor_id: (!actor.is_empty()).then(|| actor.to_owned()),
                action: (!action.is_empty() && action != "All").then(|| action.to_owned()),
                vault_id: self.audit_vault.clone(),
                outcome: None,
                since,
                until: None,
            },
            cursor,
            limit: Some(50),
        });
    }

    fn fetch_collab_sessions(
        &mut self,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
        cursor: Option<String>,
    ) {
        self.collab_loading = true;
        let user = self.collab_filter_user.trim();
        let user_id = (!user.is_empty()).then(|| UserId::new(user.to_owned()));
        bridge.send(BridgeCommand::AdminListCollabSessions {
            server_id: server_id.clone(),
            filter: AdminCollabSessionFilter {
                vault_id: self.collab_filter_vault.clone(),
                user_id,
            },
            cursor,
            limit: Some(50),
        });
    }

    fn show_users_directory(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
        narrow: bool,
    ) {
        let mut filter_changed = false;
        ui.add_space(theme::space::S);
        ui.horizontal_wrapped(|ui| {
            let search = ui.add(theme::text_field(
                TextEdit::singleline(&mut self.user_search)
                    .hint_text("Search name, username, email…")
                    .desired_width(if narrow { f32::INFINITY } else { 200.0 }),
            ));
            ui_probe::record(ctx, "admin-user-search", search.rect);
            if search.changed() {
                self.search_debounce_at = Some(Instant::now() + Duration::from_millis(250));
            }

            let role_label = self.role_filter.map_or("Role: All", |r| match r {
                ServerRole::Owner => "Role: Owner",
                ServerRole::Admin => "Role: Admin",
                ServerRole::Member => "Role: Member",
                ServerRole::Viewer => "Role: Viewer",
            });
            let role_before = self.role_filter;
            let role_cb = egui::ComboBox::from_id_salt("admin-user-filter-role")
                .icon(theme::combo_chevron)
                .selected_text(role_label)
                .show_ui(ui, |ui| {
                    theme::menu_style(ui);
                    ui.selectable_value(&mut self.role_filter, None, "All");
                    for role in [
                        ServerRole::Owner,
                        ServerRole::Admin,
                        ServerRole::Member,
                        ServerRole::Viewer,
                    ] {
                        ui.selectable_value(&mut self.role_filter, Some(role), role.as_str());
                    }
                });
            ui_probe::record(ctx, "admin-user-filter-role", role_cb.response.rect);
            filter_changed |= self.role_filter != role_before;

            let status_label = match self.status_filter {
                None => "Status: All",
                Some(false) => "Status: Active",
                Some(true) => "Status: Suspended",
            };
            let status_before = self.status_filter;
            let status_cb = egui::ComboBox::from_id_salt("admin-user-filter-status")
                .icon(theme::combo_chevron)
                .selected_text(status_label)
                .show_ui(ui, |ui| {
                    theme::menu_style(ui);
                    ui.selectable_value(&mut self.status_filter, None, "All");
                    ui.selectable_value(&mut self.status_filter, Some(false), "Active");
                    ui.selectable_value(&mut self.status_filter, Some(true), "Suspended");
                });
            ui_probe::record(ctx, "admin-user-filter-status", status_cb.response.rect);
            filter_changed |= self.status_filter != status_before;

            let create = theme::button(ui, "+ Create user…", theme::Kind::Primary);
            ui_probe::record(ctx, "admin-user-create", create.rect);
            if create.clicked() {
                self.create_user_open = true;
                self.create_role = ServerRole::Member;
                self.create_error = None;
            }
        });

        // Debounced search trigger
        if let Some(at) = self.search_debounce_at {
            if Instant::now() >= at {
                self.search_debounce_at = None;
                if self.user_search.trim() != self.last_search_sent {
                    filter_changed = true;
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(60));
            }
        }
        if filter_changed {
            self.fetch_users(bridge, server_id, None);
        }

        ui.add_space(theme::space::M);
        if self.users_loading && self.users.is_empty() {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(theme::space::ICON_SM));
                ui.weak("Loading users…");
            });
            return;
        }

        let users_snapshot = self.users.clone();
        crate::app::settings_ui::group(ui, |ui| {
            if users_snapshot.is_empty() {
                ui.add_space(theme::space::M);
                ui.weak("No matching users.");
                ui.add_space(theme::space::M);
                return;
            }
            for (idx, user) in users_snapshot.iter().enumerate() {
                if idx > 0 {
                    ui.separator();
                }
                ui.add_space(theme::space::S);
                let row_resp = ui
                    .horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = theme::space::XS;
                            ui.horizontal_wrapped(|ui| {
                                ui.strong(&user.display_name);
                                role_badge(ui, user.role.as_str());
                                let status_text =
                                    if user.disabled { "Suspended" } else { "Active" };
                                let color = if user.disabled {
                                    ui.visuals().warn_fg_color
                                } else {
                                    ui.visuals().weak_text_color()
                                };
                                ui.label(RichText::new(status_text).small().color(color));
                            });
                            let email = user
                                .email
                                .as_deref()
                                .filter(|e| !e.is_empty())
                                .map(|e| format!(" · {e}"))
                                .unwrap_or_default();
                            let last = user
                                .last_login_at
                                .map(|t| format!(" · Last active {}", relative_time(t)))
                                .unwrap_or_default();
                            ui.weak(format!("@{}{email}{last}", user.username));
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if theme::button(ui, "Manage", theme::Kind::Ghost).clicked() {
                                self.open_user_detail(bridge, server_id, user);
                            }
                        });
                    })
                    .response;
                let clickable = ui.interact(
                    row_resp.rect,
                    ui.make_persistent_id(("admin-user-row", user.id.as_str())),
                    egui::Sense::click(),
                );
                ui_probe::record(
                    ctx,
                    format!("admin-user:{}", user.id.as_str()),
                    row_resp.rect,
                );
                if clickable.clicked() {
                    self.open_user_detail(bridge, server_id, user);
                }
                ui.add_space(theme::space::S);
            }
        });

        ui.add_space(theme::space::S);
        ui.horizontal(|ui| {
            ui.weak(format!("Showing {} user(s)", self.users.len()));
            if let Some(cursor) = self.users_next_cursor.clone() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let more = ui
                        .add_enabled_ui(!self.users_loading, |ui| {
                            theme::button(ui, "Load more…", theme::Kind::Outline)
                        })
                        .inner;
                    ui_probe::record(ctx, "admin-user-load-more", more.rect);
                    if more.clicked() {
                        self.fetch_users(bridge, server_id, Some(cursor));
                    }
                });
            }
        });
    }

    fn open_user_detail(
        &mut self,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
        user: &AdminUserDto,
    ) {
        self.selected_user = Some(user.clone());
        self.selected_grants.clear();
        self.detail_display_name.clone_from(&user.display_name);
        self.detail_email = user.email.clone().unwrap_or_default();
        self.detail_role = user.role;
        self.detail_loading = true;
        self.detail_error = None;
        bridge.send(BridgeCommand::AdminGetUser {
            server_id: server_id.clone(),
            user_id: user.id.clone(),
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn show_user_detail(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
        entry: &crate::client_bridge::ServerEntryState,
        auth_mode: AuthMode,
        caller_role: ServerRole,
        narrow: bool,
    ) {
        let Some(user) = self.selected_user.clone() else {
            return;
        };

        let last_owner = is_last_active_owner(&self.users, &user);
        let target_is_owner = user.role == ServerRole::Owner;
        let caller_is_owner = caller_role == ServerRole::Owner;
        let protected_owner = target_is_owner && !caller_is_owner;
        let block_destructive = last_owner || protected_owner;
        let block_reason = if last_owner {
            "At least one active owner must remain on the server."
        } else if protected_owner {
            "Only server owners can modify owner accounts."
        } else {
            ""
        };

        let container = ui.vertical(|ui| {
            ui.add_space(theme::space::S);
            ui.horizontal_wrapped(|ui| {
                let back = theme::button(ui, "← Users", theme::Kind::Ghost);
                ui_probe::record(ctx, "admin-user-detail-back", back.rect);
                if back.clicked() {
                    self.selected_user = None;
                    self.selected_grants.clear();
                    self.detail_error = None;
                }
                ui.strong(format!("{} (@{})", user.display_name, user.username));
                role_badge(ui, if user.disabled { "Suspended" } else { "Active" });
            });

            if let Some(err) = &self.detail_error {
                ui.add_space(theme::space::XS);
                ui.colored_label(ui.visuals().error_fg_color, err);
            }

            ui.add_space(theme::space::M);
            ui.strong("Profile & Role");
            ui.add_space(theme::space::XS);
            crate::app::settings_ui::group(ui, |ui| {
                ui.add_space(theme::space::M);
                ui.label("Display name");
                ui.add(
                    theme::text_field(
                        TextEdit::singleline(&mut self.detail_display_name)
                            .desired_width(if narrow { f32::INFINITY } else { 260.0 }),
                    ),
                );
                ui.add_space(theme::space::S);
                ui.label("Email");
                ui.add(
                    theme::text_field(
                        TextEdit::singleline(&mut self.detail_email)
                            .desired_width(if narrow { f32::INFINITY } else { 260.0 }),
                    ),
                );
                ui.add_space(theme::space::S);
                ui.label("Server role");
                let role_enabled = !block_destructive && !self.detail_saving;
                let role_resp = ui
                    .add_enabled_ui(role_enabled, |ui| {
                        egui::ComboBox::from_id_salt("admin-user-detail-role")
                            .icon(theme::combo_chevron)
                            .selected_text(self.detail_role.as_str())
                            .show_ui(ui, |ui| {
                                theme::menu_style(ui);
                                for role in [
                                    ServerRole::Owner,
                                    ServerRole::Admin,
                                    ServerRole::Member,
                                    ServerRole::Viewer,
                                ] {
                                    let allowed = role != ServerRole::Owner || caller_is_owner;
                                    ui.add_enabled_ui(allowed, |ui| {
                                        ui.selectable_value(
                                            &mut self.detail_role,
                                            role,
                                            role.as_str(),
                                        )
                                        .on_disabled_hover_text(
                                            "Only server owners can assign the Owner role.",
                                        );
                                    });
                                }
                            })
                            .response
                    })
                    .inner
                    .on_disabled_hover_text(block_reason);
                ui_probe::record(ctx, "admin-user-detail-role", role_resp.rect);

                ui.add_space(theme::space::M);
                let dirty = self.detail_display_name.trim() != user.display_name
                    || self.detail_email.trim() != user.email.as_deref().unwrap_or("")
                    || self.detail_role != user.role;
                ui.horizontal_wrapped(|ui| {
                    let save = ui
                        .add_enabled_ui(dirty && !self.detail_saving && !protected_owner, |ui| {
                            theme::button(ui, "Save", theme::Kind::Primary)
                        })
                        .inner;
                    ui_probe::record(ctx, "admin-user-detail-save", save.rect);
                    if save.clicked() {
                        self.detail_saving = true;
                        bridge.send(BridgeCommand::AdminUpdateUser {
                            server_id: server_id.clone(),
                            user_id: user.id.clone(),
                            patch: AdminUpdateUserRequest {
                                display_name: Some(self.detail_display_name.trim().to_owned()),
                                email: Some(self.detail_email.trim().to_owned()),
                                role: (self.detail_role != user.role).then_some(self.detail_role),
                                disabled: None,
                            },
                        });
                    }

                    let suspend_label = if user.disabled { "Reactivate" } else { "Suspend" };
                    let suspend_enabled = (!block_destructive || user.disabled) && !protected_owner && !self.detail_saving;
                    let suspend = ui
                        .add_enabled_ui(suspend_enabled, |ui| {
                            theme::button(ui, suspend_label, theme::Kind::Outline)
                        })
                        .inner
                        .on_disabled_hover_text(block_reason);
                    ui_probe::record(ctx, "admin-user-detail-suspend", suspend.rect);
                    if suspend.clicked() {
                        self.confirm_suspend =
                            Some((user.id.clone(), user.username.clone(), !user.disabled));
                    }
                });
                ui.add_space(theme::space::M);
            });

            // Per-Vault Access Grants matrix
            ui.add_space(theme::space::XL);
            ui.strong("Vault Access Grants");
            ui.add_space(theme::space::XS);
            let role_hint = match user.role {
                ServerRole::Owner => "Owners always have Admin access on every vault.",
                ServerRole::Admin => "Admins default to Admin on all vaults unless overridden.",
                ServerRole::Member => {
                    "Member inherits each vault's default permission unless an explicit override is set below."
                }
                ServerRole::Viewer => {
                    "Viewer role is strictly read-only. Promote to Member to grant Write access."
                }
            };
            ui.weak(role_hint);
            ui.add_space(theme::space::XS);
            crate::app::settings_ui::group(ui, |ui| {
                if entry.vaults.is_empty() {
                    ui.add_space(theme::space::M);
                    ui.weak("No vaults configured on this server.");
                    ui.add_space(theme::space::M);
                } else {
                    for (idx, vault) in entry.vaults.iter().enumerate() {
                        if idx > 0 {
                            ui.separator();
                        }
                        let current_grant = self
                            .selected_grants
                            .iter()
                            .find(|g| g.vault_id == vault.id)
                            .map(|g| g.permission);
                        let busy = self.grant_busy.as_ref() == Some(&vault.id);
                        let enabled = !target_is_owner && !busy && !self.detail_loading;
                        let current_label = match current_grant {
                            None => "Default".to_owned(),
                            Some(p) => p.as_str().to_owned(),
                        };
                        ui.add_space(theme::space::S);
                        ui.horizontal(|ui| {
                            ui.label(&vault.name);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let mut next_choice = current_grant;
                                let mut changed = false;
                                let cb = ui
                                    .add_enabled_ui(enabled, |ui| {
                                        egui::ComboBox::from_id_salt((
                                            "admin-grant",
                                            user.id.as_str(),
                                            vault.id.as_str(),
                                        ))
                                        .icon(theme::combo_chevron)
                                        .selected_text(&current_label)
                                        .show_ui(ui, |ui| {
                                            theme::menu_style(ui);
                                            if ui
                                                .selectable_label(current_grant.is_none(), "Default")
                                                .clicked()
                                            {
                                                next_choice = None;
                                                changed = current_grant.is_some();
                                            }
                                            for perm in [
                                                VaultPermission::None,
                                                VaultPermission::Read,
                                                VaultPermission::Write,
                                                VaultPermission::Admin,
                                            ] {
                                                let perm_allowed = user.role != ServerRole::Viewer
                                                    || matches!(
                                                        perm,
                                                        VaultPermission::None | VaultPermission::Read
                                                    );
                                                ui.add_enabled_ui(perm_allowed, |ui| {
                                                    if ui
                                                        .selectable_label(
                                                            current_grant == Some(perm),
                                                            perm.as_str(),
                                                        )
                                                        .on_disabled_hover_text(
                                                            "Viewer role is read-only.",
                                                        )
                                                        .clicked()
                                                    {
                                                        next_choice = Some(perm);
                                                        changed = current_grant != Some(perm);
                                                    }
                                                });
                                            }
                                        })
                                        .response
                                    })
                                    .inner;
                                ui_probe::record(
                                    ctx,
                                    format!("admin-grant:{}", vault.id.as_str()),
                                    cb.rect,
                                );
                                if changed {
                                    self.grant_busy = Some(vault.id.clone());
                                    match next_choice {
                                        Some(permission) => {
                                            bridge.send(BridgeCommand::AdminSetVaultGrant {
                                                server_id: server_id.clone(),
                                                user_id: user.id.clone(),
                                                vault_id: vault.id.clone(),
                                                permission,
                                            });
                                        }
                                        None => {
                                            bridge.send(BridgeCommand::AdminDeleteVaultGrant {
                                                server_id: server_id.clone(),
                                                user_id: user.id.clone(),
                                                vault_id: vault.id.clone(),
                                            });
                                        }
                                    }
                                }
                            });
                        });
                        ui.add_space(theme::space::S);
                    }
                }
            });

            // Security & Danger Zone
            ui.add_space(theme::space::XL);
            ui.strong("Security & Danger Zone");
            ui.add_space(theme::space::XS);
            crate::app::settings_ui::group(ui, |ui| {
                if auth_mode == AuthMode::OAuth2Embedded {
                    ui.add_space(theme::space::M);
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Reset password");
                        ui.weak("Generates a temporary password and revokes active sessions.");
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let btn = ui
                                .add_enabled_ui(!protected_owner, |ui| {
                                    theme::button(ui, "Reset password", theme::Kind::Outline)
                                })
                                .inner
                                .on_disabled_hover_text(block_reason);
                            ui_probe::record(ctx, "admin-user-detail-reset-password", btn.rect);
                            if btn.clicked() {
                                zeroize_string(&mut self.reset_pw_custom);
                                self.reset_pw_revoke_sessions = true;
                                self.reset_pw_modal = Some((user.id.clone(), user.username.clone()));
                            }
                        });
                    });
                    ui.add_space(theme::space::M);
                    ui.separator();
                }

                ui.add_space(theme::space::M);
                ui.horizontal_wrapped(|ui| {
                    ui.label("Force sign-out");
                    ui.weak("Revoke all active sessions, tokens, and live collab sockets.");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let btn = ui
                            .add_enabled_ui(!protected_owner, |ui| {
                                theme::button(ui, "Force sign-out", theme::Kind::Outline)
                            })
                            .inner
                            .on_disabled_hover_text(block_reason);
                        ui_probe::record(ctx, "admin-user-detail-force-signout", btn.rect);
                        if btn.clicked() {
                            self.force_signout_oauth = true;
                            self.force_signout_modal =
                                Some((user.id.clone(), user.username.clone()));
                        }
                    });
                });
                ui.add_space(theme::space::M);
                ui.separator();

                ui.add_space(theme::space::M);
                ui.horizontal_wrapped(|ui| {
                    ui.label("Delete user");
                    ui.weak("Permanently remove this account and revoke all credentials.");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let btn = ui
                            .add_enabled_ui(!block_destructive, |ui| {
                                theme::button(ui, "Delete user", theme::Kind::Destructive)
                            })
                            .inner
                            .on_disabled_hover_text(block_reason);
                        ui_probe::record(ctx, "admin-user-detail-delete", btn.rect);
                        if btn.clicked() {
                            self.delete_user_input.clear();
                            self.delete_user_modal =
                                Some((user.id.clone(), user.username.clone()));
                        }
                    });
                });
                ui.add_space(theme::space::M);
            });
        });
        ui_probe::record(ctx, "admin-user-detail", container.response.rect);
    }

    fn show_invites_tab(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
        _narrow: bool,
    ) {
        ui.add_space(theme::space::S);
        ui.horizontal(|ui| {
            ui.strong("Invitations");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let create = theme::button(ui, "+ Create invite…", theme::Kind::Primary);
                ui_probe::record(ctx, "admin-invite-create", create.rect);
                if create.clicked() {
                    self.invite_email.clear();
                    self.invite_role = ServerRole::Member;
                    self.invite_expiry_hours = 72;
                    self.invite_grants.clear();
                    self.invite_error = None;
                    self.create_invite_open = true;
                }
            });
        });
        ui.add_space(theme::space::S);

        if self.invites_loading && self.invites.is_empty() {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(theme::space::ICON_SM));
                ui.weak("Loading invitations…");
            });
            return;
        }

        let invites_snapshot = self.invites.clone();
        crate::app::settings_ui::group(ui, |ui| {
            if invites_snapshot.is_empty() {
                ui.add_space(theme::space::M);
                ui.weak("No invitations yet.");
                ui.add_space(theme::space::M);
                return;
            }
            for (idx, invite) in invites_snapshot.iter().enumerate() {
                if idx > 0 {
                    ui.separator();
                }
                ui.add_space(theme::space::S);
                let row = ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = theme::space::XS;
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(invite.email.as_deref().unwrap_or("Open invite"));
                            role_badge(ui, invite.role.as_str());
                            let status = match invite.status {
                                InviteStatus::Pending => "pending",
                                InviteStatus::Redeemed => "redeemed",
                                InviteStatus::Expired => "expired",
                                InviteStatus::Revoked => "revoked",
                            };
                            ui.weak(status);
                        });
                        ui.weak(format!(
                            "Grants: {} · Expires {}",
                            invite.vault_grants.len(),
                            relative_time(invite.expires_at)
                        ));
                    });
                    if invite.status == InviteStatus::Pending {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let revoke = theme::button(ui, "Revoke", theme::Kind::Outline);
                            ui_probe::record(
                                ctx,
                                format!("admin-invite-revoke:{}", invite.id),
                                revoke.rect,
                            );
                            if revoke.clicked() {
                                self.confirm_revoke_invite = Some(invite.id.clone());
                            }
                        });
                    }
                });
                ui_probe::record(
                    ctx,
                    format!("admin-invite:{}", invite.id),
                    row.response.rect,
                );
                ui.add_space(theme::space::S);
            }
        });
        if let Some(cursor) = self.invites_next_cursor.clone() {
            ui.add_space(theme::space::S);
            if theme::button(ui, "Load more…", theme::Kind::Outline).clicked() {
                self.fetch_invites(bridge, server_id, Some(cursor));
            }
        }
    }

    fn show_oauth_clients_tab(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
        narrow: bool,
    ) {
        ui.add_space(theme::space::S);
        ui.horizontal_wrapped(|ui| {
            ui.add(theme::text_field(
                TextEdit::singleline(&mut self.oauth_client_search)
                    .hint_text("Filter clients by name or ID…")
                    .desired_width(if narrow { f32::INFINITY } else { 240.0 }),
            ));
            if theme::button(ui, "Refresh", theme::Kind::Outline).clicked() {
                self.fetch_oauth_clients(bridge, server_id, None);
            }
        });
        ui.add_space(theme::space::S);

        let query = self.oauth_client_search.trim().to_lowercase();
        let clients: Vec<AdminOAuthClientDto> = self
            .oauth_clients
            .iter()
            .filter(|c| {
                query.is_empty()
                    || c.client_name.to_lowercase().contains(&query)
                    || c.client_id.to_lowercase().contains(&query)
            })
            .cloned()
            .collect();

        crate::app::settings_ui::group(ui, |ui| {
            if clients.is_empty() {
                ui.add_space(theme::space::M);
                ui.weak("No OAuth clients registered.");
                ui.add_space(theme::space::M);
                return;
            }
            for (idx, client) in clients.iter().enumerate() {
                if idx > 0 {
                    ui.separator();
                }
                ui.add_space(theme::space::S);
                let row = ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = theme::space::XS;
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(&client.client_name);
                            role_badge(ui, oauth_client_kind_label(client.kind));
                        });
                        ui.label(RichText::new(&client.client_id).monospace().small().weak());
                        ui.weak(format!(
                            "Auth: {} · Created {}",
                            client.token_endpoint_auth_method,
                            relative_time(client.created_at)
                        ));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let revoke = theme::button(ui, "Revoke", theme::Kind::Destructive);
                        ui_probe::record(
                            ctx,
                            format!("admin-oauth-client-revoke:{}", client.client_id),
                            revoke.rect,
                        );
                        if revoke.clicked() {
                            self.confirm_revoke_client =
                                Some((client.client_id.clone(), client.client_name.clone()));
                        }
                    });
                });
                ui_probe::record(
                    ctx,
                    format!("admin-oauth-client:{}", client.client_id),
                    row.response.rect,
                );
                ui.add_space(theme::space::S);
            }
        });
    }

    fn show_audit_log_tab(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
        entry: &crate::client_bridge::ServerEntryState,
        narrow: bool,
    ) {
        ui.add_space(theme::space::S);
        let mut refresh = false;
        ui.horizontal_wrapped(|ui| {
            let actor = ui.add(theme::text_field(
                TextEdit::singleline(&mut self.audit_actor)
                    .hint_text("Actor ID…")
                    .desired_width(if narrow { f32::INFINITY } else { 130.0 }),
            ));
            if actor.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                refresh = true;
            }

            let action_before = self.audit_action.clone();
            let action_label = if self.audit_action.is_empty() {
                "Action: All"
            } else {
                self.audit_action.as_str()
            };
            let action_cb = egui::ComboBox::from_id_salt("admin-audit-filter-action")
                .icon(theme::combo_chevron)
                .selected_text(action_label)
                .show_ui(ui, |ui| {
                    theme::menu_style(ui);
                    for prefix in [
                        "", "oauth.", "admin.", "user.", "pat.", "vault.", "note.", "collab.",
                        "lock.",
                    ] {
                        let label = if prefix.is_empty() { "All" } else { prefix };
                        if ui
                            .selectable_label(self.audit_action == prefix, label)
                            .clicked()
                        {
                            self.audit_action = prefix.to_owned();
                        }
                    }
                });
            ui_probe::record(ctx, "admin-audit-filter-action", action_cb.response.rect);
            refresh |= self.audit_action != action_before;

            let vault_before = self.audit_vault.clone();
            let vault_label = self
                .audit_vault
                .as_ref()
                .map_or("All vaults", |v| v.as_str());
            egui::ComboBox::from_id_salt("admin-audit-filter-vault")
                .icon(theme::combo_chevron)
                .selected_text(vault_label)
                .show_ui(ui, |ui| {
                    theme::menu_style(ui);
                    ui.selectable_value(&mut self.audit_vault, None, "All vaults");
                    for v in &entry.vaults {
                        ui.selectable_value(&mut self.audit_vault, Some(v.id.clone()), &v.name);
                    }
                });
            refresh |= self.audit_vault != vault_before;

            let range_before = self.audit_range_days;
            let range_label = match self.audit_range_days {
                Some(1) => "Last 24h",
                Some(7) => "Last 7d",
                Some(30) => "Last 30d",
                _ => "All time",
            };
            egui::ComboBox::from_id_salt("admin-audit-filter-range")
                .icon(theme::combo_chevron)
                .selected_text(range_label)
                .show_ui(ui, |ui| {
                    theme::menu_style(ui);
                    ui.selectable_value(&mut self.audit_range_days, Some(1), "Last 24h");
                    ui.selectable_value(&mut self.audit_range_days, Some(7), "Last 7d");
                    ui.selectable_value(&mut self.audit_range_days, Some(30), "Last 30d");
                    ui.selectable_value(&mut self.audit_range_days, None, "All time");
                });
            refresh |= self.audit_range_days != range_before;

            if theme::button(ui, "Refresh", theme::Kind::Outline).clicked() {
                refresh = true;
            }
        });
        if refresh {
            self.fetch_audit_log(bridge, server_id, None);
        }

        ui.add_space(theme::space::S);
        let entries = self.audit_entries.clone();
        crate::app::settings_ui::group(ui, |ui| {
            if entries.is_empty() {
                ui.add_space(theme::space::M);
                ui.weak("No audit log entries match the current filter.");
                ui.add_space(theme::space::M);
                return;
            }
            for (idx, item) in entries.iter().enumerate() {
                if idx > 0 {
                    ui.separator();
                }
                ui.add_space(theme::space::S);
                let expanded = self.audit_expanded.contains(&item.id);
                let row = ui
                    .vertical(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(&item.action).monospace().strong());
                            let outcome_color = match item.outcome {
                                AuditOutcome::Success => theme::accent(ui),
                                AuditOutcome::Denied => ui.visuals().warn_fg_color,
                                AuditOutcome::Error => ui.visuals().error_fg_color,
                            };
                            let outcome_text = match item.outcome {
                                AuditOutcome::Success => "success",
                                AuditOutcome::Denied => "denied",
                                AuditOutcome::Error => "error",
                            };
                            ui.label(RichText::new(outcome_text).small().color(outcome_color));
                            ui.weak(relative_time(item.timestamp));
                        });
                        let vault_str = item
                            .vault_id
                            .as_ref()
                            .map(|v| format!(" · vault {}", v.as_str()))
                            .unwrap_or_default();
                        let ip_str = item
                            .ip_address
                            .as_deref()
                            .map(|ip| format!(" · {ip}"))
                            .unwrap_or_default();
                        ui.weak(format!("Actor: {}{vault_str}{ip_str}", item.actor_id));
                        if expanded {
                            ui.add_space(theme::space::XS);
                            let json = serde_json::to_string_pretty(&item.details)
                                .unwrap_or_else(|_| "{}".into());
                            ui.label(RichText::new(&json).monospace().small());
                            if ui.small_button("Copy JSON").clicked() {
                                ctx.copy_text(json);
                            }
                        }
                    })
                    .response;
                let click = ui.interact(
                    row.rect,
                    ui.make_persistent_id(("audit-row", &item.id)),
                    egui::Sense::click(),
                );
                ui_probe::record(ctx, format!("admin-audit-row:{}", item.id), row.rect);
                if click.clicked() {
                    if expanded {
                        self.audit_expanded.remove(&item.id);
                    } else {
                        self.audit_expanded.insert(item.id.clone());
                    }
                }
                ui.add_space(theme::space::S);
            }
        });

        if let Some(cursor) = self.audit_next_cursor.clone() {
            ui.add_space(theme::space::S);
            let more = ui
                .add_enabled_ui(!self.audit_loading, |ui| {
                    theme::button(ui, "Load more…", theme::Kind::Outline)
                })
                .inner;
            ui_probe::record(ctx, "admin-audit-load-more", more.rect);
            if more.clicked() {
                self.fetch_audit_log(bridge, server_id, Some(cursor));
            }
        }
    }

    fn show_collab_sessions_tab(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
        entry: &crate::client_bridge::ServerEntryState,
        narrow: bool,
    ) {
        ui.add_space(theme::space::S);
        let mut refresh = false;
        ui.horizontal_wrapped(|ui| {
            let vault_before = self.collab_filter_vault.clone();
            let vault_label = self
                .collab_filter_vault
                .as_ref()
                .map_or("Vault: All vaults", |v| v.as_str());
            let vault_cb = egui::ComboBox::from_id_salt("admin-collab-filter-vault")
                .icon(theme::combo_chevron)
                .selected_text(vault_label)
                .show_ui(ui, |ui| {
                    theme::menu_style(ui);
                    ui.selectable_value(&mut self.collab_filter_vault, None, "All vaults");
                    for v in &entry.vaults {
                        ui.selectable_value(
                            &mut self.collab_filter_vault,
                            Some(v.id.clone()),
                            &v.name,
                        );
                    }
                });
            ui_probe::record(ctx, "admin-collab-filter-vault", vault_cb.response.rect);
            refresh |= self.collab_filter_vault != vault_before;

            let user_field = ui.add(theme::text_field(
                TextEdit::singleline(&mut self.collab_filter_user)
                    .hint_text("Filter by user ID…")
                    .desired_width(if narrow { f32::INFINITY } else { 180.0 }),
            ));
            ui_probe::record(ctx, "admin-collab-filter-user", user_field.rect);
            if user_field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                refresh = true;
            }

            if theme::button(ui, "Refresh", theme::Kind::Outline).clicked() {
                refresh = true;
            }
        });
        if refresh {
            self.fetch_collab_sessions(bridge, server_id, None);
        }

        ui.add_space(theme::space::S);
        let sessions = self.collab_sessions.clone();
        crate::app::settings_ui::group(ui, |ui| {
            if sessions.is_empty() {
                ui.add_space(theme::space::M);
                ui.weak("No active collaborative sessions.");
                ui.add_space(theme::space::M);
                return;
            }
            for (idx, sess) in sessions.iter().enumerate() {
                if idx > 0 {
                    ui.separator();
                }
                ui.add_space(theme::space::S);
                let row = ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = theme::space::XS;
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(&sess.display_name);
                            role_badge(ui, sess.effective_permission.as_str());
                            role_badge(ui, client_kind_label(sess.client_kind));
                        });
                        let notes_preview = match sess.open_paths.len() {
                            0 => "No open notes".to_owned(),
                            1 => sess.open_paths[0].as_str().to_owned(),
                            n => format!("{} (+{} more)", sess.open_paths[0].as_str(), n - 1),
                        };
                        ui.weak(format!(
                            "Vault: {} · Notes: {notes_preview}",
                            sess.vault_id.as_str()
                        ));
                        ui.weak(format!(
                            "{} · Connected {} · Active {}",
                            sess.session_id,
                            relative_time(sess.connected_at),
                            relative_time(sess.last_activity_at)
                        ));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let disc = theme::button(ui, "Disconnect", theme::Kind::Destructive);
                        ui_probe::record(
                            ctx,
                            format!("admin-collab-disconnect:{}", sess.session_id),
                            disc.rect,
                        );
                        if disc.clicked() {
                            self.confirm_disconnect_session = Some(sess.clone());
                        }
                    });
                });
                ui_probe::record(
                    ctx,
                    format!("admin-collab-session:{}", sess.session_id),
                    row.response.rect,
                );
                ui.add_space(theme::space::S);
            }
        });
        if let Some(cursor) = self.collab_next_cursor.clone() {
            ui.add_space(theme::space::S);
            if theme::button(ui, "Load more…", theme::Kind::Outline).clicked() {
                self.fetch_collab_sessions(bridge, server_id, Some(cursor));
            }
        }
    }

    fn show_create_user_modal(
        &mut self,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
        auth_mode: AuthMode,
        caller_role: ServerRole,
    ) {
        if !self.create_user_open {
            return;
        }
        let mut close = false;
        let caller_is_owner = caller_role == ServerRole::Owner;
        let modal = egui::Modal::new(egui::Id::unique("admin-create-user-modal"))
            .frame(theme::dialog_frame(ctx));
        let resp = modal.show(ctx, |ui| {
            theme::dialog_style(ui);
            ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 460.0));
            close |= theme::dialog_header(ui, "Create user", "Close").clicked();

            ui.label("Username");
            let u = ui.add(theme::text_field(
                TextEdit::singleline(&mut self.create_username)
                    .hint_text("alice")
                    .desired_width(f32::INFINITY),
            ));
            ui_probe::record(ctx, "admin-user-create-username", u.rect);

            ui.label("Display name (optional)");
            ui.add(theme::text_field(
                TextEdit::singleline(&mut self.create_display_name).desired_width(f32::INFINITY),
            ));

            ui.label("Email (optional)");
            ui.add(theme::text_field(
                TextEdit::singleline(&mut self.create_email).desired_width(f32::INFINITY),
            ));

            ui.label("Server role");
            let role_cb = egui::ComboBox::from_id_salt("admin-user-create-role")
                .icon(theme::combo_chevron)
                .selected_text(self.create_role.as_str())
                .show_ui(ui, |ui| {
                    theme::menu_style(ui);
                    for role in [
                        ServerRole::Owner,
                        ServerRole::Admin,
                        ServerRole::Member,
                        ServerRole::Viewer,
                    ] {
                        let allowed = role != ServerRole::Owner || caller_is_owner;
                        ui.add_enabled_ui(allowed, |ui| {
                            ui.selectable_value(&mut self.create_role, role, role.as_str())
                                .on_disabled_hover_text(
                                    "Only server owners can assign the Owner role.",
                                );
                        });
                    }
                });
            ui_probe::record(ctx, "admin-user-create-role", role_cb.response.rect);

            if auth_mode == AuthMode::OAuth2Embedded {
                ui.label("Initial password (optional, min 12 chars)");
                let pw = ui.add(theme::text_field(
                    TextEdit::singleline(&mut self.create_password)
                        .password(true)
                        .desired_width(f32::INFINITY),
                ));
                ui_probe::record(ctx, "admin-user-create-password", pw.rect);
            } else {
                ui.label("External IdP subject (sub)");
                ui.add(theme::text_field(
                    TextEdit::singleline(&mut self.create_external_subject)
                        .desired_width(f32::INFINITY),
                ));
            }

            if let Some(err) = &self.create_error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }

            let valid_username = is_valid_username(&self.create_username);
            let valid_pw = auth_mode != AuthMode::OAuth2Embedded
                || self.create_password.is_empty()
                || self.create_password.len() >= 12;

            ui.add_space(theme::space::S);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let submit = ui
                        .add_enabled_ui(
                            valid_username && valid_pw && !self.create_submitting,
                            |ui| theme::button(ui, "Create user", theme::Kind::Primary),
                        )
                        .inner;
                    ui_probe::record(ctx, "admin-user-create-submit", submit.rect);
                    let cancel = theme::button(ui, "Cancel", theme::Kind::Outline);
                    if submit.clicked() {
                        self.create_submitting = true;
                        self.create_error = None;
                        let dn = self.create_display_name.trim();
                        let em = self.create_email.trim();
                        let sub = self.create_external_subject.trim();
                        bridge.send(BridgeCommand::AdminCreateUser {
                            server_id: server_id.clone(),
                            request: AdminCreateUserRequest {
                                username: self.create_username.trim().to_owned(),
                                display_name: (!dn.is_empty()).then(|| dn.to_owned()),
                                email: (!em.is_empty()).then(|| em.to_owned()),
                                role: self.create_role,
                                password: (auth_mode == AuthMode::OAuth2Embedded
                                    && !self.create_password.is_empty())
                                .then(|| self.create_password.clone()),
                                external_subject: (auth_mode == AuthMode::OAuth2External
                                    && !sub.is_empty())
                                .then(|| sub.to_owned()),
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
            zeroize_string(&mut self.create_password);
            self.create_user_open = false;
            self.create_error = None;
        }
    }

    fn show_user_detail_modals(
        &mut self,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
    ) {
        if let Some((user_id, username, disable)) = self.confirm_suspend.clone() {
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("admin-suspend-modal"))
                .frame(theme::dialog_frame(ctx));
            let resp = modal.show(ctx, |ui| {
                theme::dialog_style(ui);
                ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 440.0));
                let title = if disable {
                    "Suspend user?"
                } else {
                    "Reactivate user?"
                };
                close |= theme::dialog_header(ui, title, "Close").clicked();
                ui.label(if disable {
                    format!(
                        "Suspend @{username}? They will be unable to sign in or use existing tokens, and any active collaborative sessions will be terminated immediately."
                    )
                } else {
                    format!("Reactivate @{username} so they can sign in again?")
                });
                let (submit, cancel) = theme::dialog_actions(
                    ui,
                    if disable { "Suspend" } else { "Reactivate" },
                    disable,
                );
                if submit.clicked() {
                    self.detail_saving = true;
                    bridge.send(BridgeCommand::AdminUpdateUser {
                        server_id: server_id.clone(),
                        user_id: user_id.clone(),
                        patch: AdminUpdateUserRequest {
                            disabled: Some(disable),
                            ..Default::default()
                        },
                    });
                    close = true;
                }
                if cancel.clicked() {
                    close = true;
                }
            });
            if close || resp.should_close() {
                self.confirm_suspend = None;
            }
        }

        if let Some((user_id, username)) = self.reset_pw_modal.clone() {
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("admin-reset-pw-modal"))
                .frame(theme::dialog_frame(ctx));
            let resp = modal.show(ctx, |ui| {
                theme::dialog_style(ui);
                ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 440.0));
                close |=
                    theme::dialog_header(ui, &format!("Reset password for @{username}"), "Close")
                        .clicked();
                ui.label(
                    "Leave blank to generate a secure temporary password (min 12 chars if set).",
                );
                ui.add(theme::text_field(
                    TextEdit::singleline(&mut self.reset_pw_custom)
                        .password(true)
                        .hint_text("Optional custom password")
                        .desired_width(f32::INFINITY),
                ));
                ui.checkbox(
                    &mut self.reset_pw_revoke_sessions,
                    "Revoke all active sessions",
                );
                let ok = self.reset_pw_custom.is_empty() || self.reset_pw_custom.len() >= 12;
                ui.add_space(theme::space::S);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let submit = ui
                            .add_enabled_ui(ok && !self.reset_pw_submitting, |ui| {
                                theme::button(ui, "Reset password", theme::Kind::Primary)
                            })
                            .inner;
                        let cancel = theme::button(ui, "Cancel", theme::Kind::Outline);
                        if submit.clicked() {
                            self.reset_pw_submitting = true;
                            bridge.send(BridgeCommand::AdminResetPassword {
                                server_id: server_id.clone(),
                                user_id: user_id.clone(),
                                request: AdminResetPasswordRequest {
                                    new_password: (!self.reset_pw_custom.is_empty())
                                        .then(|| self.reset_pw_custom.clone()),
                                    revoke_sessions: self.reset_pw_revoke_sessions,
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
                zeroize_string(&mut self.reset_pw_custom);
                self.reset_pw_modal = None;
            }
        }

        if let Some((temp_pw, revoked)) = self.temp_password_modal.clone() {
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("admin-temp-pw-modal"))
                .frame(theme::dialog_frame(ctx));
            let resp = modal.show(ctx, |ui| {
                theme::dialog_style(ui);
                ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 460.0));
                close |= theme::dialog_header(ui, "Temporary password", "Close").clicked();
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    "Copy this temporary password now. It will not be shown again.",
                );
                if revoked > 0 {
                    ui.weak(format!("{revoked} active session(s) revoked."));
                }
                let mut display = temp_pw.clone();
                ui.add(theme::text_field(
                    TextEdit::singleline(&mut display)
                        .font(egui::FontId::monospace(13.0))
                        .interactive(false)
                        .desired_width(f32::INFINITY),
                ));
                ui.horizontal(|ui| {
                    if theme::button(ui, "Copy password", theme::Kind::Outline).clicked() {
                        ctx.copy_text(temp_pw.clone());
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::button(ui, "Done", theme::Kind::Primary).clicked() {
                            close = true;
                        }
                    });
                });
            });
            ui_probe::record(ctx, "admin-user-detail-temp-password", resp.response.rect);
            if (close || resp.should_close())
                && let Some((mut pw, _)) = self.temp_password_modal.take()
            {
                zeroize_string(&mut pw);
            }
        }

        if let Some((user_id, username)) = self.force_signout_modal.clone() {
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("admin-force-signout-modal"))
                .frame(theme::dialog_frame(ctx));
            let resp = modal.show(ctx, |ui| {
                theme::dialog_style(ui);
                ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 440.0));
                close |= theme::dialog_header(ui, "Force sign-out?", "Close").clicked();
                ui.label(format!(
                    "Sign out @{username} from all active sessions and disconnect live collaborative sockets immediately?"
                ));
                ui.checkbox(
                    &mut self.force_signout_oauth,
                    "Also revoke OAuth access & refresh tokens",
                );
                let (submit, cancel) = theme::dialog_actions(ui, "Force sign-out", true);
                if submit.clicked() {
                    self.force_signout_submitting = true;
                    bridge.send(BridgeCommand::AdminRevokeUserSessions {
                        server_id: server_id.clone(),
                        user_id: user_id.clone(),
                        include_oauth_tokens: Some(self.force_signout_oauth),
                    });
                }
                if cancel.clicked() {
                    close = true;
                }
            });
            if close || resp.should_close() {
                self.force_signout_modal = None;
            }
        }

        if let Some((user_id, username)) = self.delete_user_modal.clone() {
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("admin-delete-user-modal"))
                .frame(theme::dialog_frame(ctx));
            let resp = modal.show(ctx, |ui| {
                theme::dialog_style(ui);
                ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 460.0));
                close |= theme::dialog_header(ui, "Delete user permanently?", "Close").clicked();
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!(
                        "All tokens and active collaborative sessions for @{username} will be terminated immediately. Type '{username}' to confirm."
                    ),
                );
                let input = ui.add(
                    theme::text_field(
                        TextEdit::singleline(&mut self.delete_user_input)
                            .hint_text(&username)
                            .desired_width(f32::INFINITY),
                    ),
                );
                ui_probe::record(ctx, "admin-user-delete-input", input.rect);
                let matches = self.delete_user_input == username;
                ui.add_space(theme::space::S);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let confirm = ui
                            .add_enabled_ui(matches && !self.delete_user_submitting, |ui| {
                                theme::button(ui, "Delete user", theme::Kind::Destructive)
                            })
                            .inner;
                        ui_probe::record(ctx, "admin-user-delete-confirm", confirm.rect);
                        let cancel = theme::button(ui, "Cancel", theme::Kind::Outline);
                        if confirm.clicked() {
                            self.delete_user_submitting = true;
                            bridge.send(BridgeCommand::AdminDeleteUser {
                                server_id: server_id.clone(),
                                user_id: user_id.clone(),
                            });
                        }
                        if cancel.clicked() {
                            close = true;
                        }
                    });
                });
            });
            if close || resp.should_close() {
                self.delete_user_modal = None;
                self.delete_user_input.clear();
            }
        }
    }

    fn show_create_invite_modal(
        &mut self,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
        entry: &crate::client_bridge::ServerEntryState,
        caller_role: ServerRole,
    ) {
        if !self.create_invite_open {
            return;
        }
        let mut close = false;
        let caller_is_owner = caller_role == ServerRole::Owner;
        let modal = egui::Modal::new(egui::Id::unique("admin-create-invite-modal"))
            .frame(theme::dialog_frame(ctx));
        let resp = modal.show(ctx, |ui| {
            theme::dialog_style(ui);
            ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 480.0));
            close |= theme::dialog_header(ui, "Create invitation", "Close").clicked();

            ui.label("Email (optional)");
            ui.add(theme::text_field(
                TextEdit::singleline(&mut self.invite_email)
                    .hint_text("colleague@example.com")
                    .desired_width(f32::INFINITY),
            ));

            ui.label("Server role");
            egui::ComboBox::from_id_salt("admin-invite-role")
                .icon(theme::combo_chevron)
                .selected_text(self.invite_role.as_str())
                .show_ui(ui, |ui| {
                    theme::menu_style(ui);
                    for role in [
                        ServerRole::Owner,
                        ServerRole::Admin,
                        ServerRole::Member,
                        ServerRole::Viewer,
                    ] {
                        let allowed = role != ServerRole::Owner || caller_is_owner;
                        ui.add_enabled_ui(allowed, |ui| {
                            ui.selectable_value(&mut self.invite_role, role, role.as_str());
                        });
                    }
                });

            ui.label("Expires in");
            egui::ComboBox::from_id_salt("admin-invite-expiry")
                .icon(theme::combo_chevron)
                .selected_text(format!("{} hours", self.invite_expiry_hours))
                .show_ui(ui, |ui| {
                    theme::menu_style(ui);
                    for (hours, label) in [
                        (24, "24 hours"),
                        (72, "72 hours"),
                        (168, "7 days"),
                        (720, "30 days"),
                    ] {
                        ui.selectable_value(&mut self.invite_expiry_hours, hours, label);
                    }
                });

            if !entry.vaults.is_empty() {
                ui.add_space(theme::space::S);
                ui.label(RichText::new("Initial vault grants (optional)").strong());
                for vault in &entry.vaults {
                    let current = self.invite_grants.get(&vault.id).copied();
                    ui.horizontal(|ui| {
                        ui.label(&vault.name);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let label = current.map_or("Default", |p| p.as_str());
                            egui::ComboBox::from_id_salt(("invite-grant", vault.id.as_str()))
                                .icon(theme::combo_chevron)
                                .selected_text(label)
                                .show_ui(ui, |ui| {
                                    theme::menu_style(ui);
                                    if ui.selectable_label(current.is_none(), "Default").clicked() {
                                        self.invite_grants.remove(&vault.id);
                                    }
                                    for perm in [
                                        VaultPermission::None,
                                        VaultPermission::Read,
                                        VaultPermission::Write,
                                        VaultPermission::Admin,
                                    ] {
                                        let allowed = self.invite_role != ServerRole::Viewer
                                            || matches!(
                                                perm,
                                                VaultPermission::None | VaultPermission::Read
                                            );
                                        ui.add_enabled_ui(allowed, |ui| {
                                            if ui
                                                .selectable_label(
                                                    current == Some(perm),
                                                    perm.as_str(),
                                                )
                                                .clicked()
                                            {
                                                self.invite_grants.insert(vault.id.clone(), perm);
                                            }
                                        });
                                    }
                                });
                        });
                    });
                }
            }

            if let Some(err) = &self.invite_error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }

            ui.add_space(theme::space::S);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let submit = ui
                        .add_enabled_ui(!self.invite_submitting, |ui| {
                            theme::button(ui, "Create invite", theme::Kind::Primary)
                        })
                        .inner;
                    ui_probe::record(ctx, "admin-invite-submit", submit.rect);
                    let cancel = theme::button(ui, "Cancel", theme::Kind::Outline);
                    if submit.clicked() {
                        self.invite_submitting = true;
                        self.invite_error = None;
                        let em = self.invite_email.trim();
                        bridge.send(BridgeCommand::AdminCreateInvite {
                            server_id: server_id.clone(),
                            request: CreateInviteRequest {
                                email: (!em.is_empty()).then(|| em.to_owned()),
                                role: self.invite_role,
                                vault_grants: self.invite_grants.clone(),
                                expires_in_hours: self.invite_expiry_hours,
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
            self.create_invite_open = false;
            self.invite_error = None;
        }
    }

    fn show_invite_secret_modal(&mut self, ctx: &egui::Context) {
        let Some((url, token)) = self.invite_secret_modal.clone() else {
            return;
        };
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("admin-invite-secret-modal"))
            .frame(theme::dialog_frame(ctx));
        let resp = modal.show(ctx, |ui| {
            theme::dialog_style(ui);
            ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 480.0));
            close |= theme::dialog_header(ui, "Invitation link created", "Close").clicked();
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "Copy this invite link now. The secret token is only shown once.",
            );
            let mut url_display = url.clone();
            ui.add(theme::text_field(
                TextEdit::singleline(&mut url_display)
                    .font(egui::FontId::monospace(13.0))
                    .interactive(false)
                    .desired_width(f32::INFINITY),
            ));
            ui.horizontal(|ui| {
                if theme::button(ui, "Copy invite link", theme::Kind::Outline).clicked() {
                    ctx.copy_text(url.clone());
                }
                if theme::button(ui, "Copy token", theme::Kind::Ghost).clicked() {
                    ctx.copy_text(token.clone());
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::button(ui, "Done", theme::Kind::Primary).clicked() {
                        close = true;
                    }
                });
            });
        });
        ui_probe::record(ctx, "admin-invite-secret", resp.response.rect);
        if (close || resp.should_close())
            && let Some((mut u, mut t)) = self.invite_secret_modal.take()
        {
            zeroize_string(&mut u);
            zeroize_string(&mut t);
        }
    }

    fn show_revoke_modals(
        &mut self,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
    ) {
        if let Some(invite_id) = self.confirm_revoke_invite.clone() {
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("admin-revoke-invite-modal"))
                .frame(theme::dialog_frame(ctx));
            let resp = modal.show(ctx, |ui| {
                theme::dialog_style(ui);
                ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 420.0));
                close |= theme::dialog_header(ui, "Revoke invitation?", "Close").clicked();
                ui.label("This invitation link will immediately stop working.");
                let (submit, cancel) = theme::dialog_actions(ui, "Revoke", true);
                if submit.clicked() {
                    bridge.send(BridgeCommand::AdminRevokeInvite {
                        server_id: server_id.clone(),
                        invite_id: invite_id.clone(),
                    });
                    close = true;
                }
                if cancel.clicked() {
                    close = true;
                }
            });
            if close || resp.should_close() {
                self.confirm_revoke_invite = None;
            }
        }

        if let Some((client_id, client_name)) = self.confirm_revoke_client.clone() {
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("admin-revoke-client-modal"))
                .frame(theme::dialog_frame(ctx));
            let resp = modal.show(ctx, |ui| {
                theme::dialog_style(ui);
                ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 460.0));
                close |= theme::dialog_header(ui, "Revoke OAuth client?", "Close").clicked();
                ui.label(format!(
                    "Revoke '{client_name}'? All access tokens, refresh tokens, and active collaborative WebSocket sessions issued to ALL users for this client will be invalidated immediately."
                ));
                let (submit, cancel) = theme::dialog_actions(ui, "Revoke client", true);
                if submit.clicked() {
                    bridge.send(BridgeCommand::AdminRevokeOAuthClient {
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
                self.confirm_revoke_client = None;
            }
        }
    }

    fn show_disconnect_collab_modal(
        &mut self,
        ctx: &egui::Context,
        bridge: &mut ClientBridge,
        server_id: &ServerId,
    ) {
        let Some(sess) = self.confirm_disconnect_session.clone() else {
            return;
        };
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("admin-disconnect-collab-modal"))
            .frame(theme::dialog_frame(ctx));
        let resp = modal.show(ctx, |ui| {
            theme::dialog_style(ui);
            ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 460.0));
            close |= theme::dialog_header(ui, "Disconnect collaborative session?", "Close").clicked();
            ui.label(format!(
                "Disconnect {}'s session ({}) on {}? Pending edits will be flushed to disk and the peer will be disconnected immediately.",
                sess.display_name,
                sess.session_id,
                sess.vault_id.as_str()
            ));
            ui.add_space(theme::space::S);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let confirm = ui
                        .add_enabled_ui(!self.disconnecting_session, |ui| {
                            theme::button(ui, "Disconnect", theme::Kind::Destructive)
                        })
                        .inner;
                    ui_probe::record(ctx, "admin-collab-disconnect-confirm", confirm.rect);
                    let cancel = theme::button(ui, "Cancel", theme::Kind::Outline);
                    if confirm.clicked() {
                        self.disconnecting_session = true;
                        bridge.send(BridgeCommand::AdminDisconnectCollabSession {
                            server_id: server_id.clone(),
                            session_id: sess.session_id.clone(),
                        });
                    }
                    if cancel.clicked() {
                        close = true;
                    }
                });
            });
        });
        if close || resp.should_close() {
            self.confirm_disconnect_session = None;
            self.disconnecting_session = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_user(id: &str, role: ServerRole, disabled: bool) -> AdminUserDto {
        AdminUserDto {
            id: UserId::new(id),
            username: id.to_owned(),
            display_name: id.to_owned(),
            email: None,
            external_subject: None,
            role,
            disabled,
            created_at: Utc::now(),
            last_login_at: None,
        }
    }

    #[test]
    fn last_active_owner_guard_blocks_sole_owner_and_allows_when_two_active_owners_exist() {
        let alice = sample_user("alice", ServerRole::Owner, false);
        let bob = sample_user("bob", ServerRole::Member, false);
        let suspended_owner = sample_user("carol", ServerRole::Owner, true);
        let users = vec![alice.clone(), bob.clone(), suspended_owner.clone()];
        assert!(is_last_active_owner(&users, &alice));
        assert!(!is_last_active_owner(&users, &bob));
        assert!(!is_last_active_owner(&users, &suspended_owner));

        let dave = sample_user("dave", ServerRole::Owner, false);
        let two_owners = vec![alice.clone(), dave.clone()];
        assert!(!is_last_active_owner(&two_owners, &alice));
        assert!(!is_last_active_owner(&two_owners, &dave));
    }

    #[test]
    fn username_validation_enforces_spec_charset_and_length() {
        assert!(is_valid_username("alice"));
        assert!(is_valid_username("bob.chen_1-2"));
        assert!(!is_valid_username("a"));
        assert!(!is_valid_username("bad space"));
        assert!(!is_valid_username("bad/slash"));
    }
}
