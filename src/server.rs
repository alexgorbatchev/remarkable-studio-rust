//! Local HTTP + WebSocket live painting studio server.
//!
//! Serves the embedded real-time browser canvas viewer, broadcasts live stroke updates over `/ws`,
//! and exposes compact REST endpoints for CLI and MCP clients.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, broadcast};

use crate::error::{Error, Result};
use crate::render::{
    DEFAULT_CROP_MAX_DIM, DEFAULT_FULL_MAX_DIM, StudioRenderer, ViewMode, ViewOptions,
};
use crate::session::{PaintReceipt, RevisionSummary, SessionStatus, StudioSession};

const VIEWER_HTML: &str = include_str!("viewer.html");

/// Persisted connection record written to `<session_dir>/session.json` while a server is active.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointFile {
    pub url: String,
    pub pid: u32,
}

impl EndpointFile {
    /// Returns `<session_dir>/session.json`.
    pub fn path(session_dir: &Path) -> PathBuf {
        session_dir.join("session.json")
    }

    /// Writes `session.json` into `session_dir`.
    pub fn write(&self, session_dir: &Path) -> Result<()> {
        std::fs::create_dir_all(session_dir)?;
        let bytes = serde_json::to_vec_pretty(self)?;
        std::fs::write(Self::path(session_dir), bytes)?;
        Ok(())
    }

    /// Reads `session.json` if present.
    pub fn read(session_dir: &Path) -> Option<Self> {
        let raw = std::fs::read(Self::path(session_dir)).ok()?;
        serde_json::from_slice(&raw).ok()
    }
}

/// Event broadcast over WebSocket whenever the canvas changes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LiveEvent {
    pub kind: String,
    pub rev: usize,
    pub strokes_added: usize,
    pub total_strokes: usize,
}

/// Shared state held by the live Axum server.
pub struct StudioState {
    pub session: Mutex<StudioSession>,
    pub renderer: Mutex<StudioRenderer>,
    pub events: broadcast::Sender<LiveEvent>,
}

impl StudioState {
    /// Creates shared state wrapping `session`.
    pub fn new(session: StudioSession) -> Arc<Self> {
        let (tx, _) = broadcast::channel(64);
        Arc::new(Self {
            session: Mutex::new(session),
            renderer: Mutex::new(StudioRenderer::new()),
            events: tx,
        })
    }
}

/// Request body for `POST /api/paint`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaintRequest {
    pub dsl: String,
    #[serde(default)]
    pub view: Option<String>,
    #[serde(default)]
    pub grid: bool,
    #[serde(default)]
    pub max_dim: Option<u32>,
}

/// Response body for `POST /api/paint`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaintResponse {
    pub receipt: PaintReceipt,
    pub line: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub png_base64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// Request body for `POST /api/undo` and `POST /api/redo`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CountRequest {
    #[serde(default = "default_one")]
    pub count: usize,
}

fn default_one() -> usize {
    1
}

/// Query parameters for `GET /api/render.png`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct RenderQuery {
    pub mode: Option<String>,
    pub grid: Option<bool>,
    pub max_dim: Option<u32>,
    pub rev: Option<usize>,
    pub layer: Option<String>,
}

/// Query parameters for `GET /api/sample`.
#[derive(Clone, Debug, Deserialize)]
pub struct SampleQuery {
    pub x: f32,
    pub y: f32,
    /// Revision to sample. Defaults to the newest.
    pub rev: Option<usize>,
}

/// Response body for `GET /api/sample`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SampleResponse {
    pub x: f32,
    pub y: f32,
    pub hex: String,
}

/// Builds the Axum router for the live painting studio.
pub fn build_router(state: Arc<StudioState>) -> Router {
    Router::new()
        .route("/", get(index_handler))
        .route("/ws", get(ws_handler))
        .route("/api/status", get(status_handler))
        .route("/api/history", get(history_handler))
        .route("/api/paint", post(paint_handler))
        .route("/api/undo", post(undo_handler))
        .route("/api/redo", post(redo_handler))
        .route("/api/sample", get(sample_handler))
        .route("/api/render.png", get(render_handler))
        .route("/api/export.rm", get(export_handler))
        .with_state(state)
}

/// Handle returned when launching an embedded or background studio server.
pub struct RunningServer {
    pub addr: SocketAddr,
    pub url: String,
    pub state: Arc<StudioState>,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
    join: tokio::task::JoinHandle<()>,
}

impl RunningServer {
    /// Stops the server cleanly and waits for its task to exit.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = self.join.await;
    }
}

/// Binds `127.0.0.1:port` (use `0` for an ephemeral port), writes `session.json`, and spawns the server.
pub async fn spawn_server(session: StudioSession, port: u16) -> Result<RunningServer> {
    let dir = session.dir().to_path_buf();
    let state = StudioState::new(session);
    let router = build_router(Arc::clone(&state));
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let addr = listener.local_addr()?;
    let url = format!("http://{addr}");

    EndpointFile {
        url: url.clone(),
        pid: std::process::id(),
    }
    .write(&dir)?;

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let join = tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    Ok(RunningServer {
        addr,
        url,
        state,
        shutdown_tx: Some(shutdown_tx),
        join,
    })
}

async fn index_handler() -> Html<&'static str> {
    Html(VIEWER_HTML)
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<Arc<StudioState>>) -> Response {
    ws.on_upgrade(move |socket| handle_ws(socket, state))
}

async fn handle_ws(mut socket: WebSocket, state: Arc<StudioState>) {
    let mut rx = state.events.subscribe();
    while let Ok(evt) = rx.recv().await {
        if let Ok(text) = serde_json::to_string(&evt)
            && socket.send(Message::Text(text.into())).await.is_err()
        {
            break;
        }
    }
}

async fn status_handler(State(state): State<Arc<StudioState>>) -> Json<SessionStatus> {
    let session = state.session.lock().await;
    Json(session.status())
}

async fn history_handler(State(state): State<Arc<StudioState>>) -> Json<Vec<RevisionSummary>> {
    let session = state.session.lock().await;
    Json(session.history_summaries())
}

async fn paint_handler(
    State(state): State<Arc<StudioState>>,
    Json(req): Json<PaintRequest>,
) -> std::result::Result<Json<PaintResponse>, (StatusCode, String)> {
    let mut session = state.session.lock().await;
    let receipt = session
        .paint(&req.dsl)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

    let mut renderer = state.renderer.lock().await;
    renderer.invalidate_above(receipt.rev.saturating_sub(1));

    let (png_base64, width, height) = if let Some(view_spec) = req.view.as_deref()
        && !view_spec.eq_ignore_ascii_case("none")
    {
        let mode =
            ViewMode::parse(view_spec).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        let default_dim = match mode {
            ViewMode::Full => DEFAULT_FULL_MAX_DIM,
            ViewMode::Auto | ViewMode::Crop(_) => DEFAULT_CROP_MAX_DIM,
        };
        let rendered = renderer
            .render_view(
                &session,
                &ViewOptions {
                    mode,
                    max_dim: req.max_dim.unwrap_or(default_dim),
                    grid: req.grid,
                    rev: Some(receipt.rev),
                    layer: None,
                    ..ViewOptions::default()
                },
            )
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        (
            Some(BASE64.encode(&rendered.png)),
            Some(rendered.width),
            Some(rendered.height),
        )
    } else {
        (None, None, None)
    };

    let _ = state.events.send(LiveEvent {
        kind: "paint".to_string(),
        rev: receipt.rev,
        strokes_added: receipt.strokes_added,
        total_strokes: receipt.total_strokes,
    });

    let line = receipt.compact_line();
    Ok(Json(PaintResponse {
        receipt,
        line,
        png_base64,
        width,
        height,
    }))
}

async fn undo_handler(
    State(state): State<Arc<StudioState>>,
    Json(req): Json<CountRequest>,
) -> std::result::Result<Json<PaintResponse>, (StatusCode, String)> {
    let mut session = state.session.lock().await;
    let receipt = session
        .undo(req.count)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let _ = state.events.send(LiveEvent {
        kind: "undo".to_string(),
        rev: receipt.rev,
        strokes_added: 0,
        total_strokes: receipt.total_strokes,
    });
    let line = receipt.compact_line();
    Ok(Json(PaintResponse {
        receipt,
        line,
        png_base64: None,
        width: None,
        height: None,
    }))
}

async fn redo_handler(
    State(state): State<Arc<StudioState>>,
    Json(req): Json<CountRequest>,
) -> std::result::Result<Json<PaintResponse>, (StatusCode, String)> {
    let mut session = state.session.lock().await;
    let receipt = session
        .redo(req.count)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let _ = state.events.send(LiveEvent {
        kind: "redo".to_string(),
        rev: receipt.rev,
        strokes_added: receipt.strokes_added,
        total_strokes: receipt.total_strokes,
    });
    let line = receipt.compact_line();
    Ok(Json(PaintResponse {
        receipt,
        line,
        png_base64: None,
        width: None,
        height: None,
    }))
}

async fn sample_handler(
    State(state): State<Arc<StudioState>>,
    Query(q): Query<SampleQuery>,
) -> std::result::Result<Json<SampleResponse>, (StatusCode, String)> {
    let session = state.session.lock().await;
    let mut renderer = state.renderer.lock().await;
    let hex = renderer
        .sample_hex(&session, q.rev.unwrap_or(session.rev()), q.x, q.y)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(SampleResponse {
        x: q.x,
        y: q.y,
        hex,
    }))
}

async fn render_handler(
    State(state): State<Arc<StudioState>>,
    Query(q): Query<RenderQuery>,
) -> std::result::Result<Response, (StatusCode, String)> {
    let mode = match q.mode.as_deref() {
        Some(spec) => {
            ViewMode::parse(spec).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
        }
        None => ViewMode::Full,
    };
    let default_dim = match mode {
        ViewMode::Full => DEFAULT_FULL_MAX_DIM,
        ViewMode::Auto | ViewMode::Crop(_) => DEFAULT_CROP_MAX_DIM,
    };
    let opts = ViewOptions {
        mode,
        max_dim: q.max_dim.unwrap_or(default_dim),
        grid: q.grid.unwrap_or(false),
        rev: q.rev,
        layer: q.layer,
        ..ViewOptions::default()
    };
    let session = state.session.lock().await;
    let mut renderer = state.renderer.lock().await;
    let out = renderer
        .render_view(&session, &opts)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(([(header::CONTENT_TYPE, "image/png")], out.png).into_response())
}

async fn export_handler(
    State(state): State<Arc<StudioState>>,
) -> std::result::Result<Response, (StatusCode, String)> {
    let session = state.session.lock().await;
    let bytes = session
        .to_rm_bytes()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"painting.rm\"",
            ),
        ],
        bytes,
    )
        .into_response())
}

/// Checks whether a live studio server recorded in `session_dir/session.json` is reachable.
pub async fn probe_live_server(session_dir: &Path) -> Option<String> {
    let ep = EndpointFile::read(session_dir)?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(400))
        .build()
        .ok()?;
    let resp = client
        .get(format!("{}/api/status", ep.url))
        .send()
        .await
        .ok()?;
    resp.status().is_success().then_some(ep.url)
}

/// Sends a paint request to a live server at `base_url`.
pub async fn remote_paint(base_url: &str, req: &PaintRequest) -> Result<PaintResponse> {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base_url}/api/paint"))
        .json(req)
        .send()
        .await
        .map_err(|e| Error::Http(e.to_string()))?;
    if !resp.status().is_success() {
        let msg = resp.text().await.unwrap_or_default();
        return Err(Error::Http(msg));
    }
    resp.json::<PaintResponse>()
        .await
        .map_err(|e| Error::Http(e.to_string()))
}

/// Sends an undo or redo request to a live server at `base_url`.
pub async fn remote_undo_redo(base_url: &str, op: &str, count: usize) -> Result<PaintResponse> {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base_url}/api/{op}"))
        .json(&CountRequest { count })
        .send()
        .await
        .map_err(|e| Error::Http(e.to_string()))?;
    if !resp.status().is_success() {
        let msg = resp.text().await.unwrap_or_default();
        return Err(Error::Http(msg));
    }
    resp.json::<PaintResponse>()
        .await
        .map_err(|e| Error::Http(e.to_string()))
}
