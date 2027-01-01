//! Remote [`ProfileClient`] mapping `/v1/profile/*` endpoints.

use crate::{
    error::ClientError,
    remote::http::{HttpTransport, append_query},
    traits::{BoxFuture, ProfileClient},
};
use http::Method;
use rustidian_protocol::{
    DrawingLibraryDto, FrecencyDto, FrecencyRecordRequest, HomeNoteDto, HomeNoteTargetDto,
    HotkeysDto, ProfilePreferencesDto, ProfilePreferencesPatch, ThemeCssDto,
};
use std::collections::BTreeMap;

/// Remote implementation of [`ProfileClient`] targeting `/v1/profile/*`.
#[derive(Clone)]
pub struct RemoteProfileClient {
    http: HttpTransport,
}

impl RemoteProfileClient {
    #[must_use]
    pub fn new(http: HttpTransport) -> Self {
        Self { http }
    }
}

impl ProfileClient for RemoteProfileClient {
    fn get_preferences(&self) -> BoxFuture<'_, Result<ProfilePreferencesDto, ClientError>> {
        Box::pin(async move { self.http.get_json("/v1/profile/preferences").await })
    }

    fn patch_preferences(
        &self,
        patch: ProfilePreferencesPatch,
    ) -> BoxFuture<'_, Result<ProfilePreferencesDto, ClientError>> {
        Box::pin(async move {
            self.http
                .patch_json("/v1/profile/preferences", &[], &patch)
                .await
        })
    }

    fn get_theme_css(&self) -> BoxFuture<'_, Result<ThemeCssDto, ClientError>> {
        Box::pin(async move { self.http.get_json("/v1/profile/theme-css").await })
    }

    fn put_theme_css(&self, css: String) -> BoxFuture<'_, Result<ThemeCssDto, ClientError>> {
        let body = serde_json::json!({ "css": css });
        Box::pin(async move {
            self.http
                .put_json("/v1/profile/theme-css", &[], &body)
                .await
        })
    }

    fn get_hotkeys(&self) -> BoxFuture<'_, Result<HotkeysDto, ClientError>> {
        Box::pin(async move { self.http.get_json("/v1/profile/hotkeys").await })
    }

    fn put_hotkeys(
        &self,
        bindings: BTreeMap<String, Vec<String>>,
    ) -> BoxFuture<'_, Result<HotkeysDto, ClientError>> {
        let body = serde_json::json!({ "bindings": bindings });
        Box::pin(async move { self.http.put_json("/v1/profile/hotkeys", &[], &body).await })
    }

    fn get_home_note(&self) -> BoxFuture<'_, Result<HomeNoteDto, ClientError>> {
        Box::pin(async move { self.http.get_json("/v1/profile/home-note").await })
    }

    fn put_home_note(
        &self,
        target: Option<HomeNoteTargetDto>,
    ) -> BoxFuture<'_, Result<HomeNoteDto, ClientError>> {
        let body = serde_json::json!({ "target": target });
        Box::pin(async move {
            self.http
                .put_json("/v1/profile/home-note", &[], &body)
                .await
        })
    }

    fn get_frecency(
        &self,
        limit: Option<usize>,
    ) -> BoxFuture<'_, Result<FrecencyDto, ClientError>> {
        let mut params = Vec::new();
        if let Some(l) = limit {
            params.push(("limit", l.to_string()));
        }
        let path = append_query("/v1/profile/frecency", &params);
        Box::pin(async move { self.http.get_json(&path).await })
    }

    fn record_open(&self, req: FrecencyRecordRequest) -> BoxFuture<'_, Result<(), ClientError>> {
        Box::pin(async move {
            self.http
                .request_empty(Method::POST, "/v1/profile/frecency", &[], Some(&req))
                .await
        })
    }

    fn get_drawing_library(&self) -> BoxFuture<'_, Result<DrawingLibraryDto, ClientError>> {
        Box::pin(async move { self.http.get_json("/v1/profile/drawing-library").await })
    }

    fn put_drawing_library(
        &self,
        library: DrawingLibraryDto,
    ) -> BoxFuture<'_, Result<DrawingLibraryDto, ClientError>> {
        Box::pin(async move {
            self.http
                .put_json("/v1/profile/drawing-library", &[], &library)
                .await
        })
    }
}
