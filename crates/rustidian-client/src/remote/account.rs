//! Remote [`AccountClient`] mapping `/v1/me/*` endpoints.

use crate::{
    error::ClientError,
    remote::http::{HttpTransport, encode_path_segment},
    traits::{AccountClient, BoxFuture},
};
use http::Method;
use rustidian_protocol::{
    ChangePasswordRequest, CreatePatRequest, CreatePatResponse, OAuthConsentDto, PatSummaryDto,
    SessionDto, UpdateProfileRequest, UserProfileDto,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct ItemsWrapper<T> {
    items: Vec<T>,
}

/// Remote implementation of [`AccountClient`] targeting `/v1/me/*`.
#[derive(Clone)]
pub struct RemoteAccountClient {
    http: HttpTransport,
}

impl RemoteAccountClient {
    #[must_use]
    pub fn new(http: HttpTransport) -> Self {
        Self { http }
    }
}

impl AccountClient for RemoteAccountClient {
    fn get_me(&self) -> BoxFuture<'_, Result<UserProfileDto, ClientError>> {
        Box::pin(async move { self.http.get_json("/v1/me").await })
    }

    fn update_me(
        &self,
        patch: UpdateProfileRequest,
    ) -> BoxFuture<'_, Result<UserProfileDto, ClientError>> {
        Box::pin(async move { self.http.patch_json("/v1/me", &[], &patch).await })
    }

    fn change_password(
        &self,
        req: ChangePasswordRequest,
    ) -> BoxFuture<'_, Result<(), ClientError>> {
        Box::pin(async move {
            self.http
                .request_empty(Method::POST, "/v1/me/password", &[], Some(&req))
                .await
        })
    }

    fn list_sessions(&self) -> BoxFuture<'_, Result<Vec<SessionDto>, ClientError>> {
        Box::pin(async move {
            let resp = self
                .http
                .send_raw(Method::GET, "/v1/me/sessions", &[], None, None)
                .await?;
            if let Ok(list) = serde_json::from_slice::<Vec<SessionDto>>(&resp.body) {
                return Ok(list);
            }
            let wrapped: ItemsWrapper<SessionDto> = serde_json::from_slice(&resp.body)?;
            Ok(wrapped.items)
        })
    }

    fn revoke_session(&self, session_id: &str) -> BoxFuture<'_, Result<(), ClientError>> {
        let path = format!("/v1/me/sessions/{}", encode_path_segment(session_id));
        Box::pin(async move { self.http.delete_empty(&path).await })
    }

    fn list_tokens(&self) -> BoxFuture<'_, Result<Vec<PatSummaryDto>, ClientError>> {
        Box::pin(async move {
            let resp = self
                .http
                .send_raw(Method::GET, "/v1/me/tokens", &[], None, None)
                .await?;
            if let Ok(list) = serde_json::from_slice::<Vec<PatSummaryDto>>(&resp.body) {
                return Ok(list);
            }
            let wrapped: ItemsWrapper<PatSummaryDto> = serde_json::from_slice(&resp.body)?;
            Ok(wrapped.items)
        })
    }

    fn create_token(
        &self,
        req: CreatePatRequest,
    ) -> BoxFuture<'_, Result<CreatePatResponse, ClientError>> {
        Box::pin(async move { self.http.post_json("/v1/me/tokens", &req).await })
    }

    fn revoke_token(&self, token_id: &str) -> BoxFuture<'_, Result<(), ClientError>> {
        let path = format!("/v1/me/tokens/{}", encode_path_segment(token_id));
        Box::pin(async move { self.http.delete_empty(&path).await })
    }

    fn list_oauth_consents(&self) -> BoxFuture<'_, Result<Vec<OAuthConsentDto>, ClientError>> {
        Box::pin(async move {
            let resp = self
                .http
                .send_raw(Method::GET, "/v1/me/oauth-consents", &[], None, None)
                .await?;
            if let Ok(list) = serde_json::from_slice::<Vec<OAuthConsentDto>>(&resp.body) {
                return Ok(list);
            }
            let wrapped: ItemsWrapper<OAuthConsentDto> = serde_json::from_slice(&resp.body)?;
            Ok(wrapped.items)
        })
    }

    fn revoke_oauth_consent(&self, client_id: &str) -> BoxFuture<'_, Result<(), ClientError>> {
        let path = format!("/v1/me/oauth-consents/{}", encode_path_segment(client_id));
        Box::pin(async move { self.http.delete_empty(&path).await })
    }
}
