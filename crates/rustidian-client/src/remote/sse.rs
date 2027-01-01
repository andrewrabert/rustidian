//! Server-Sent Events (SSE) subscriber (`GET /v1/vaults/{vault_id}/events`)
//! with `Last-Event-ID` tracking, exponential jittered backoff reconnect, and
//! `vault.resync_required` propagation.

use crate::{
    error::ClientError,
    registry::ServerTransport,
    remote::{
        http::{HttpTransport, encode_path_segment},
        runtime::{TaskSpawner, sleep},
    },
    traits::EventStream,
};
use chrono::Utc;
use futures_util::StreamExt;
use http::StatusCode;
use rustidian_protocol::{EventEnvelope, ServerEvent, VaultId};
use std::time::Duration;

const INITIAL_BACKOFF_MS: u64 = 500;
const MAX_BACKOFF_MS: u64 = 30_000;

/// Incremental SSE frame parser handling `id:`, `event:`, `data:`, `retry:`, and comments.
#[derive(Default)]
pub struct SseLineParser {
    buffer: String,
    current_id: Option<String>,
    current_event: Option<String>,
    data_lines: Vec<String>,
}

/// One parsed SSE event frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedSseFrame {
    pub id: Option<String>,
    pub event: Option<String>,
    pub data: String,
}

impl SseLineParser {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds raw UTF-8 chunk bytes into the parser and returns any complete SSE frames.
    pub fn push_bytes(&mut self, bytes: &[u8]) -> Vec<ParsedSseFrame> {
        self.buffer.push_str(&String::from_utf8_lossy(bytes));
        let mut out = Vec::new();
        while let Some(pos) = self.buffer.find('\n') {
            let mut line = self.buffer.drain(..=pos).collect::<String>();
            if line.ends_with('\n') {
                line.pop();
            }
            if line.ends_with('\r') {
                line.pop();
            }
            if line.is_empty() {
                if !self.data_lines.is_empty() {
                    let data = self.data_lines.join("\n");
                    self.data_lines.clear();
                    out.push(ParsedSseFrame {
                        id: self.current_id.take(),
                        event: self.current_event.take(),
                        data,
                    });
                } else {
                    self.current_event = None;
                }
                continue;
            }
            if line.starts_with(':') {
                continue;
            }
            let (field, value) = match line.split_once(':') {
                Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
                None => (line.as_str(), ""),
            };
            match field {
                "id" => self.current_id = Some(value.to_owned()),
                "event" => self.current_event = Some(value.to_owned()),
                "data" => self.data_lines.push(value.to_owned()),
                _ => {}
            }
        }
        out
    }
}

/// Spawns a reconnecting SSE subscription task for `{vault_id}`.
pub fn spawn_sse_subscription(
    runtime: &TaskSpawner,
    http: HttpTransport,
    vault_id: VaultId,
    initial_last_event_id: Option<String>,
) -> EventStream {
    let (tx, rx) = async_channel::unbounded();
    runtime.spawn(async move {
        let mut last_event_id = initial_last_event_id;
        let mut backoff_ms = INITIAL_BACKOFF_MS;
        let rel_path = format!(
            "/v1/vaults/{}/events",
            encode_path_segment(vault_id.as_str())
        );

        loop {
            if tx.is_closed() {
                break;
            }
            match run_sse_once(&http, &rel_path, &vault_id, &mut last_event_id, &tx).await {
                Ok(SseExit::ChannelClosed) => break,
                Ok(SseExit::ResyncRequired(reason)) => {
                    last_event_id = None;
                    let envelope = EventEnvelope {
                        id: String::new(),
                        event: ServerEvent::VaultResyncRequired { reason },
                        vault_id: vault_id.clone(),
                        vault_revision: 0,
                        timestamp: Utc::now(),
                        mutation_id: None,
                    };
                    if tx.send(Ok(envelope)).await.is_err() {
                        break;
                    }
                    backoff_ms = INITIAL_BACKOFF_MS;
                }
                Ok(SseExit::StreamEnded) => {
                    backoff_ms = INITIAL_BACKOFF_MS;
                }
                Err(err) if err.is_unauthorized() => {
                    let _ = tx.send(Err(err)).await;
                    break;
                }
                Err(_err) => {
                    // Transient network failure; reconnect with jittered exponential backoff.
                }
            }

            let jitter = fastrand::u64(..=(backoff_ms / 2).max(1));
            sleep(Duration::from_millis(backoff_ms + jitter)).await;
            backoff_ms = (backoff_ms * 2).min(MAX_BACKOFF_MS);
        }
    });
    EventStream::new(rx)
}

enum SseExit {
    ChannelClosed,
    StreamEnded,
    ResyncRequired(String),
}

async fn run_sse_once(
    http: &HttpTransport,
    rel_path: &str,
    vault_id: &VaultId,
    last_event_id: &mut Option<String>,
    tx: &async_channel::Sender<Result<EventEnvelope, ClientError>>,
) -> Result<SseExit, ClientError> {
    let bearer = http.current_bearer()?;
    match &http.endpoint().transport {
        #[cfg(unix)]
        ServerTransport::UnixSocket(socket_path) => {
            use http_body_util::{BodyExt, Empty};
            use hyper::body::Bytes;
            use hyper_util::rt::TokioIo;
            use tokio::net::UnixStream;

            let stream = UnixStream::connect(socket_path)
                .await
                .map_err(|e| ClientError::Transport(e.to_string()))?;
            let io = TokioIo::new(stream);
            let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
                .await
                .map_err(|e| ClientError::Transport(e.to_string()))?;
            tokio::spawn(async move {
                let _ = conn.await;
            });

            let mut req_builder = hyper::Request::builder()
                .method(http::Method::GET)
                .uri(rel_path)
                .header("Host", "localhost")
                .header("Accept", "text/event-stream");
            if let Some(tok) = bearer.as_deref() {
                req_builder = req_builder.header("Authorization", format!("Bearer {tok}"));
            }
            if let Some(id) = last_event_id.as_deref() {
                req_builder = req_builder.header("Last-Event-ID", id);
            }
            let req = req_builder
                .body(Empty::<Bytes>::new())
                .map_err(|e| ClientError::Protocol(e.to_string()))?;
            let resp = sender
                .send_request(req)
                .await
                .map_err(|e| ClientError::Transport(e.to_string()))?;
            let status = resp.status();
            if status == StatusCode::GONE {
                return Ok(SseExit::ResyncRequired(
                    "SSE Last-Event-ID expired (410 Gone)".into(),
                ));
            }
            if !status.is_success() {
                let body = resp
                    .into_body()
                    .collect()
                    .await
                    .map(|c| c.to_bytes().to_vec())
                    .unwrap_or_default();
                return Err(crate::remote::http::parse_error_response(status, &body));
            }

            let mut parser = SseLineParser::new();
            let mut body = resp.into_body();
            while let Some(frame_res) = body.frame().await {
                let frame = frame_res.map_err(|e| ClientError::Transport(e.to_string()))?;
                if let Some(data) = frame.data_ref() {
                    for sse in parser.push_bytes(data) {
                        if let Some(exit) =
                            dispatch_sse_frame(sse, vault_id, last_event_id, tx).await?
                        {
                            return Ok(exit);
                        }
                    }
                }
            }
            Ok(SseExit::StreamEnded)
        }
        #[cfg(not(unix))]
        ServerTransport::UnixSocket(_) => Err(ClientError::Transport(
            "Unix socket SSE unsupported on this platform".into(),
        )),
        _ => {
            let url = http.full_url(rel_path);
            let mut req = http
                .reqwest_client()
                .get(&url)
                .header("Accept", "text/event-stream");
            if let Some(tok) = bearer.as_deref() {
                req = req.bearer_auth(tok);
            }
            if let Some(id) = last_event_id.as_deref() {
                req = req.header("Last-Event-ID", id);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| ClientError::Transport(e.to_string()))?;
            let status = resp.status();
            if status == StatusCode::GONE {
                return Ok(SseExit::ResyncRequired(
                    "SSE Last-Event-ID expired (410 Gone)".into(),
                ));
            }
            if !status.is_success() {
                let bytes = resp.bytes().await.unwrap_or_default();
                return Err(crate::remote::http::parse_error_response(status, &bytes));
            }

            let mut parser = SseLineParser::new();
            let mut stream = resp.bytes_stream();
            while let Some(chunk_res) = stream.next().await {
                let chunk = chunk_res.map_err(|e| ClientError::Transport(e.to_string()))?;
                for sse in parser.push_bytes(&chunk) {
                    if let Some(exit) = dispatch_sse_frame(sse, vault_id, last_event_id, tx).await?
                    {
                        return Ok(exit);
                    }
                }
            }
            Ok(SseExit::StreamEnded)
        }
    }
}

async fn dispatch_sse_frame(
    frame: ParsedSseFrame,
    vault_id: &VaultId,
    last_event_id: &mut Option<String>,
    tx: &async_channel::Sender<Result<EventEnvelope, ClientError>>,
) -> Result<Option<SseExit>, ClientError> {
    if let Some(id) = frame.id.as_ref().filter(|s| !s.is_empty()) {
        *last_event_id = Some(id.clone());
    }
    let envelope: EventEnvelope = match serde_json::from_str(&frame.data) {
        Ok(env) => env,
        Err(_) => {
            // Fallback for bare ServerEvent payloads without full envelope.
            let event: ServerEvent = match serde_json::from_str(&frame.data) {
                Ok(ev) => ev,
                Err(_) => return Ok(None),
            };
            EventEnvelope {
                id: frame.id.unwrap_or_default(),
                event,
                vault_id: vault_id.clone(),
                vault_revision: 0,
                timestamp: Utc::now(),
                mutation_id: None,
            }
        }
    };
    if !envelope.id.is_empty() {
        *last_event_id = Some(envelope.id.clone());
    }
    if tx.send(Ok(envelope)).await.is_err() {
        return Ok(Some(SseExit::ChannelClosed));
    }
    Ok(None)
}
