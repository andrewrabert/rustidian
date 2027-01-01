//! Remote [`AdminClient`] mapping `/v1/admin/*` endpoints.

use crate::{
    error::ClientError,
    remote::http::{HttpTransport, append_query, encode_path_segment},
    traits::{AdminClient, AdminCollabSessionFilter, BoxFuture, UserListFilter},
};
use http::Method;
use rustidian_protocol::{
    AdminCollabSessionDto, AdminCreateUserRequest, AdminCreateUserResponse, AdminInviteDto,
    AdminOAuthClientDto, AdminResetPasswordRequest, AdminResetPasswordResponse,
    AdminUpdateUserRequest, AdminUserDto, AdminVaultGrantDto, AuditLogEntryDto, AuditLogFilter,
    AuditOutcome, CreateInviteRequest, CreateInviteResponse, InviteStatus, PaginatedResponse,
    SetVaultGrantRequest, UserId, VaultId, VaultPermission,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct ItemsWrapper<T> {
    items: Vec<T>,
}

/// Remote implementation of [`AdminClient`] targeting `/v1/admin/*`.
#[derive(Clone)]
pub struct RemoteAdminClient {
    http: HttpTransport,
}

impl RemoteAdminClient {
    #[must_use]
    pub fn new(http: HttpTransport) -> Self {
        Self { http }
    }
}

impl AdminClient for RemoteAdminClient {
    fn list_users(
        &self,
        filter: UserListFilter,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<PaginatedResponse<AdminUserDto>, ClientError>> {
        let mut params = Vec::new();
        if let Some(q) = filter.q {
            params.push(("q", q));
        }
        if let Some(role) = filter.role {
            params.push(("role", role.as_str().to_owned()));
        }
        if let Some(disabled) = filter.disabled {
            params.push(("disabled", disabled.to_string()));
        }
        if let Some(c) = cursor {
            params.push(("cursor", c.to_owned()));
        }
        if let Some(l) = limit {
            params.push(("limit", l.to_string()));
        }
        let path = append_query("/v1/admin/users", &params);
        Box::pin(async move { self.http.get_json(&path).await })
    }

    fn create_user(
        &self,
        req: AdminCreateUserRequest,
    ) -> BoxFuture<'_, Result<AdminCreateUserResponse, ClientError>> {
        Box::pin(async move { self.http.post_json("/v1/admin/users", &req).await })
    }

    fn get_user(&self, user_id: &UserId) -> BoxFuture<'_, Result<AdminUserDto, ClientError>> {
        let path = format!("/v1/admin/users/{}", encode_path_segment(user_id.as_str()));
        Box::pin(async move { self.http.get_json(&path).await })
    }

    fn update_user(
        &self,
        user_id: &UserId,
        patch: AdminUpdateUserRequest,
    ) -> BoxFuture<'_, Result<AdminUserDto, ClientError>> {
        let path = format!("/v1/admin/users/{}", encode_path_segment(user_id.as_str()));
        Box::pin(async move { self.http.patch_json(&path, &[], &patch).await })
    }

    fn delete_user(&self, user_id: &UserId) -> BoxFuture<'_, Result<(), ClientError>> {
        let path = format!("/v1/admin/users/{}", encode_path_segment(user_id.as_str()));
        Box::pin(async move { self.http.delete_empty(&path).await })
    }

    fn reset_user_password(
        &self,
        user_id: &UserId,
        req: AdminResetPasswordRequest,
    ) -> BoxFuture<'_, Result<AdminResetPasswordResponse, ClientError>> {
        let path = format!(
            "/v1/admin/users/{}/reset-password",
            encode_path_segment(user_id.as_str())
        );
        Box::pin(async move { self.http.post_json(&path, &req).await })
    }

    fn revoke_user_sessions(
        &self,
        user_id: &UserId,
        include_oauth_tokens: Option<bool>,
    ) -> BoxFuture<'_, Result<(), ClientError>> {
        let base = format!(
            "/v1/admin/users/{}/sessions",
            encode_path_segment(user_id.as_str())
        );
        let mut params = Vec::new();
        if let Some(inc) = include_oauth_tokens {
            params.push(("include_oauth_tokens", inc.to_string()));
        }
        let path = append_query(&base, &params);
        Box::pin(async move { self.http.delete_empty(&path).await })
    }

    fn list_user_vault_grants(
        &self,
        user_id: &UserId,
    ) -> BoxFuture<'_, Result<Vec<AdminVaultGrantDto>, ClientError>> {
        let path = format!(
            "/v1/admin/users/{}/vault-grants",
            encode_path_segment(user_id.as_str())
        );
        Box::pin(async move {
            let resp = self
                .http
                .send_raw(Method::GET, &path, &[], None, None)
                .await?;
            if let Ok(list) = serde_json::from_slice::<Vec<AdminVaultGrantDto>>(&resp.body) {
                return Ok(list);
            }
            let wrapped: ItemsWrapper<AdminVaultGrantDto> = serde_json::from_slice(&resp.body)?;
            Ok(wrapped.items)
        })
    }

    fn set_user_vault_grant(
        &self,
        user_id: &UserId,
        vault_id: &VaultId,
        permission: VaultPermission,
    ) -> BoxFuture<'_, Result<AdminVaultGrantDto, ClientError>> {
        let path = format!(
            "/v1/admin/users/{}/vault-grants/{}",
            encode_path_segment(user_id.as_str()),
            encode_path_segment(vault_id.as_str())
        );
        let body = SetVaultGrantRequest { permission };
        Box::pin(async move { self.http.put_json(&path, &[], &body).await })
    }

    fn delete_user_vault_grant(
        &self,
        user_id: &UserId,
        vault_id: &VaultId,
    ) -> BoxFuture<'_, Result<(), ClientError>> {
        let path = format!(
            "/v1/admin/users/{}/vault-grants/{}",
            encode_path_segment(user_id.as_str()),
            encode_path_segment(vault_id.as_str())
        );
        Box::pin(async move { self.http.delete_empty(&path).await })
    }

    fn list_invites(
        &self,
        status: Option<InviteStatus>,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<PaginatedResponse<AdminInviteDto>, ClientError>> {
        let mut params = Vec::new();
        if let Some(st) = status {
            let s = match st {
                InviteStatus::Pending => "pending",
                InviteStatus::Redeemed => "redeemed",
                InviteStatus::Expired => "expired",
                InviteStatus::Revoked => "revoked",
            };
            params.push(("status", s.to_owned()));
        }
        if let Some(c) = cursor {
            params.push(("cursor", c.to_owned()));
        }
        if let Some(l) = limit {
            params.push(("limit", l.to_string()));
        }
        let path = append_query("/v1/admin/invites", &params);
        Box::pin(async move { self.http.get_json(&path).await })
    }

    fn create_invite(
        &self,
        req: CreateInviteRequest,
    ) -> BoxFuture<'_, Result<CreateInviteResponse, ClientError>> {
        Box::pin(async move { self.http.post_json("/v1/admin/invites", &req).await })
    }

    fn revoke_invite(&self, invite_id: &str) -> BoxFuture<'_, Result<(), ClientError>> {
        let path = format!("/v1/admin/invites/{}", encode_path_segment(invite_id));
        Box::pin(async move { self.http.delete_empty(&path).await })
    }

    fn list_oauth_clients(
        &self,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<PaginatedResponse<AdminOAuthClientDto>, ClientError>> {
        let mut params = Vec::new();
        if let Some(c) = cursor {
            params.push(("cursor", c.to_owned()));
        }
        if let Some(l) = limit {
            params.push(("limit", l.to_string()));
        }
        let path = append_query("/v1/admin/oauth-clients", &params);
        Box::pin(async move { self.http.get_json(&path).await })
    }

    fn revoke_oauth_client(&self, client_id: &str) -> BoxFuture<'_, Result<(), ClientError>> {
        let path = format!("/v1/admin/oauth-clients/{}", encode_path_segment(client_id));
        Box::pin(async move { self.http.delete_empty(&path).await })
    }

    fn list_audit_log(
        &self,
        filter: AuditLogFilter,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<PaginatedResponse<AuditLogEntryDto>, ClientError>> {
        let mut params = Vec::new();
        if let Some(a) = filter.actor_id {
            params.push(("actor_id", a));
        }
        if let Some(act) = filter.action {
            params.push(("action", act));
        }
        if let Some(vid) = filter.vault_id {
            params.push(("vault_id", vid.0));
        }
        if let Some(outcome) = filter.outcome {
            let s = match outcome {
                AuditOutcome::Success => "success",
                AuditOutcome::Denied => "denied",
                AuditOutcome::Error => "error",
            };
            params.push(("outcome", s.to_owned()));
        }
        if let Some(since) = filter.since {
            params.push(("since", since.to_rfc3339()));
        }
        if let Some(until) = filter.until {
            params.push(("until", until.to_rfc3339()));
        }
        if let Some(c) = cursor {
            params.push(("cursor", c.to_owned()));
        }
        if let Some(l) = limit {
            params.push(("limit", l.to_string()));
        }
        let path = append_query("/v1/admin/audit-log", &params);
        Box::pin(async move { self.http.get_json(&path).await })
    }

    fn list_collab_sessions(
        &self,
        filter: AdminCollabSessionFilter,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<PaginatedResponse<AdminCollabSessionDto>, ClientError>> {
        let mut params = Vec::new();
        if let Some(vid) = filter.vault_id {
            params.push(("vault_id", vid.0));
        }
        if let Some(uid) = filter.user_id {
            params.push(("user_id", uid.0));
        }
        if let Some(c) = cursor {
            params.push(("cursor", c.to_owned()));
        }
        if let Some(l) = limit {
            params.push(("limit", l.to_string()));
        }
        let path = append_query("/v1/admin/collab/sessions", &params);
        Box::pin(async move { self.http.get_json(&path).await })
    }

    fn disconnect_collab_session(
        &self,
        session_id: &str,
    ) -> BoxFuture<'_, Result<(), ClientError>> {
        let path = format!(
            "/v1/admin/collab/sessions/{}",
            encode_path_segment(session_id)
        );
        Box::pin(async move { self.http.delete_empty(&path).await })
    }
}
