//! Standard MCP JSON-RPC 2.0 server exposing token-efficient painting tools over stdio.

use std::io::{BufRead, Write};
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};

use crate::error::Result;
use crate::render::{DEFAULT_CROP_MAX_DIM, DEFAULT_FULL_MAX_DIM, SheetTile, ViewMode, ViewOptions};
use crate::server::{LiveEvent, StudioState};

/// Stateful MCP JSON-RPC handler bound to a live [`StudioState`].
pub struct McpHandler {
    state: Arc<StudioState>,
    viewer_url: Option<String>,
}

impl McpHandler {
    /// Creates an MCP handler backed by `state` and optional live browser `viewer_url`.
    pub fn new(state: Arc<StudioState>, viewer_url: Option<String>) -> Self {
        Self { state, viewer_url }
    }

    /// Processes a single JSON-RPC 2.0 request object and returns an optional JSON-RPC response
    /// (`None` for notifications with no `id`).
    pub async fn handle_message(&self, msg: Value) -> Option<Value> {
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        // Notifications carry no `id` and expect no reply.
        let id = id?;

        let result = match method {
            "initialize" => Ok(json!({
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "remarkable-studio",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tool_definitions() })),
            "tools/call" => self.call_tool(&params).await,
            other => Err(format!("unknown method '{other}'")),
        };

        Some(match result {
            Ok(val) => json!({ "jsonrpc": "2.0", "id": id, "result": val }),
            Err(err) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32602, "message": err }
            }),
        })
    }

    async fn call_tool(&self, params: &Value) -> std::result::Result<Value, String> {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing tool name".to_string())?;
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));

        match name {
            "studio_paint" => {
                let dsl = args
                    .get("dsl")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "studio_paint requires string field 'dsl'".to_string())?;
                let view = args.get("view").and_then(Value::as_str).unwrap_or("none");
                let grid = args.get("grid").and_then(Value::as_bool).unwrap_or(false);
                let max_dim = args
                    .get("max_dim")
                    .and_then(Value::as_u64)
                    .map(|v| v as u32);

                let mut session = self.state.session.lock().await;
                let receipt = session.paint(dsl).map_err(|e| e.to_string())?;
                let mut renderer = self.state.renderer.lock().await;
                renderer.invalidate_above(receipt.rev.saturating_sub(1));

                let mut content = vec![json!({ "type": "text", "text": receipt.compact_line() })];
                if !view.eq_ignore_ascii_case("none") {
                    let mode = ViewMode::parse(view).map_err(|e| e.to_string())?;
                    let default_dim = match mode {
                        ViewMode::Full => DEFAULT_FULL_MAX_DIM,
                        ViewMode::Auto | ViewMode::Crop(_) => DEFAULT_CROP_MAX_DIM,
                    };
                    let rendered = renderer
                        .render_view(
                            &session,
                            &ViewOptions {
                                mode,
                                max_dim: max_dim.unwrap_or(default_dim),
                                grid,
                                rev: Some(receipt.rev),
                                layer: None,
                                ..ViewOptions::default()
                            },
                        )
                        .map_err(|e| e.to_string())?;
                    content.push(json!({
                        "type": "image",
                        "data": BASE64.encode(&rendered.png),
                        "mimeType": "image/png"
                    }));
                }

                let _ = self.state.events.send(LiveEvent {
                    kind: "paint".to_string(),
                    rev: receipt.rev,
                    strokes_added: receipt.strokes_added,
                    total_strokes: receipt.total_strokes,
                });

                Ok(json!({ "content": content }))
            }
            "studio_view" => {
                let mode_str = args.get("mode").and_then(Value::as_str).unwrap_or("full");
                let mode = ViewMode::parse(mode_str).map_err(|e| e.to_string())?;
                let default_dim = match mode {
                    ViewMode::Full => DEFAULT_FULL_MAX_DIM,
                    ViewMode::Auto | ViewMode::Crop(_) => DEFAULT_CROP_MAX_DIM,
                };
                let max_dim = args
                    .get("max_dim")
                    .and_then(Value::as_u64)
                    .map(|v| v as u32)
                    .unwrap_or(default_dim);
                let grid = args.get("grid").and_then(Value::as_bool).unwrap_or(true);
                let rev = args.get("rev").and_then(Value::as_u64).map(|v| v as usize);
                let layer = args
                    .get("layer")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                let compare = args
                    .get("compare")
                    .and_then(Value::as_str)
                    .map(std::path::PathBuf::from);
                let grayscale = args
                    .get("grayscale")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let diff = args.get("diff").and_then(Value::as_bool).unwrap_or(false);
                let sheet = args.get("sheet").and_then(Value::as_str);

                let session = self.state.session.lock().await;
                let mut renderer = self.state.renderer.lock().await;
                let rendered = if let Some(spec) = sheet {
                    let tiles = SheetTile::parse_spec(spec).map_err(|e| e.to_string())?;
                    renderer
                        .render_contact_sheet(
                            &session,
                            &tiles,
                            max_dim,
                            grid,
                            rev,
                            layer.as_deref(),
                        )
                        .map_err(|e| e.to_string())?
                } else {
                    renderer
                        .render_view(
                            &session,
                            &ViewOptions {
                                mode,
                                max_dim,
                                grid,
                                rev,
                                layer,
                                compare,
                                grayscale,
                                diff,
                            },
                        )
                        .map_err(|e| e.to_string())?
                };
                let mae_suffix = rendered
                    .luma_mae
                    .map(|m| format!(" luma_mae={m:.2}"))
                    .unwrap_or_default();
                let summary = format!(
                    "rev={} {}x{} region={:.0},{:.0},{:.0},{:.0}{mae_suffix}",
                    rendered.rev,
                    rendered.width,
                    rendered.height,
                    rendered.region.min_x,
                    rendered.region.min_y,
                    rendered.region.max_x,
                    rendered.region.max_y,
                );
                Ok(json!({
                    "content": [
                        { "type": "text", "text": summary },
                        { "type": "image", "data": BASE64.encode(&rendered.png), "mimeType": "image/png" }
                    ]
                }))
            }
            "studio_undo" | "studio_redo" => {
                let count = args
                    .get("count")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize)
                    .unwrap_or(1);
                let mut session = self.state.session.lock().await;
                let receipt = if name == "studio_undo" {
                    session.undo(count).map_err(|e| e.to_string())?
                } else {
                    session.redo(count).map_err(|e| e.to_string())?
                };
                let _ = self.state.events.send(LiveEvent {
                    kind: name.trim_start_matches("studio_").to_string(),
                    rev: receipt.rev,
                    strokes_added: receipt.strokes_added,
                    total_strokes: receipt.total_strokes,
                });
                Ok(json!({
                    "content": [{ "type": "text", "text": receipt.compact_line() }]
                }))
            }
            "studio_sample" => {
                let x = args
                    .get("x")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| "studio_sample requires numeric 'x'".to_string())?
                    as f32;
                let y = args
                    .get("y")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| "studio_sample requires numeric 'y'".to_string())?
                    as f32;
                let session = self.state.session.lock().await;
                let mut renderer = self.state.renderer.lock().await;
                let hex = renderer
                    .sample_hex(&session, session.rev(), x, y)
                    .map_err(|e| e.to_string())?;
                Ok(json!({
                    "content": [{ "type": "text", "text": format!("{x:.0},{y:.0} {hex}") }]
                }))
            }
            "studio_status" => {
                let exact = args.get("exact").and_then(Value::as_bool).unwrap_or(false);
                let session = self.state.session.lock().await;
                let st = if exact {
                    session.status_exact().map_err(|e| e.to_string())?
                } else {
                    session.status()
                };
                let mut val = serde_json::to_value(st).map_err(|e| e.to_string())?;
                if let Some(url) = &self.viewer_url
                    && let Some(obj) = val.as_object_mut()
                {
                    obj.insert("viewer_url".to_string(), json!(url));
                }
                Ok(json!({
                    "content": [{ "type": "text", "text": val.to_string() }]
                }))
            }
            "studio_export" => {
                let path = args
                    .get("output")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "studio_export requires string field 'output'".to_string())?;
                let session = self.state.session.lock().await;
                let bytes = session.to_rm_bytes().map_err(|e| e.to_string())?;
                std::fs::write(path, &bytes).map_err(|e| e.to_string())?;
                Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": format!("exported {} ({} bytes, rev={})", path, bytes.len(), session.rev())
                    }]
                }))
            }
            other => Err(format!("unknown tool '{other}'")),
        }
    }
}

/// Runs the newline-delimited JSON-RPC loop over arbitrary `BufRead` / `Write` streams.
pub async fn run_mcp_stdio<R: BufRead, W: Write>(
    handler: &McpHandler,
    mut reader: R,
    mut writer: W,
) -> Result<()> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {e}") }
                });
                writeln!(writer, "{err}")?;
                writer.flush()?;
                continue;
            }
        };
        if let Some(resp) = handler.handle_message(msg).await {
            writeln!(writer, "{resp}")?;
            writer.flush()?;
        }
    }
    Ok(())
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "studio_paint",
            "description": "Execute compact painting DSL strokes (0..1000 top-left grid: use, layer, clip/cut/spline, unclip, union ... end, stamp def/stamp/along, s, l, dot, arc, glaze, oval, grad, poly, blob, hatch, grain, ribbon, striate) on the live native reMarkable canvas. Returns a 1-line receipt by default; set view='auto'|'full'|'crop:x,y,w,h' to attach a compact PNG.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "dsl": { "type": "string", "description": "Compact newline- or semicolon-separated painting DSL commands." },
                    "view": { "type": "string", "description": "Optional preview mode: none (default), full, auto, or crop:x,y,w,h." },
                    "grid": { "type": "boolean", "description": "Overlay numbered 0..1000 coordinate grid on returned PNG." },
                    "max_dim": { "type": "integer", "description": "Longest output edge in pixels (defaults to 512 full / 384 crop)." }
                },
                "required": ["dsl"]
            }
        },
        {
            "name": "studio_view",
            "description": "Render a token-efficient PNG snapshot of the live canvas (full, auto-cropped to last edit, or explicit crop:x,y,w,h) with optional 0..1000 grid overlay and sight-size reference comparison/diff.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": { "type": "string", "description": "full, auto, or crop:x,y,w,h." },
                    "grid": { "type": "boolean", "description": "Overlay numbered 0..1000 grid (default true)." },
                    "max_dim": { "type": "integer" },
                    "rev": { "type": "integer" },
                    "layer": { "type": "string" },
                    "compare": { "type": "string", "description": "Optional reference image path rendered side-by-side with matching coordinates." },
                    "grayscale": { "type": "boolean", "description": "Desaturate the reference panel for monochrome value studies." },
                    "diff": { "type": "boolean", "description": "Append a 3rd signed luminance-error heatmap panel (blue = too bright, red = too dark)." },
                    "sheet": { "type": "string", "description": "Optional semicolon-separated contact sheet spec (e.g. 'full;crest:180,40,380,320;fuji:500,360,260,210')." }
                }
            }
        },
        {
            "name": "studio_undo",
            "description": "Roll back the last N painting batches.",
            "inputSchema": {
                "type": "object",
                "properties": { "count": { "type": "integer", "minimum": 1 } }
            }
        },
        {
            "name": "studio_redo",
            "description": "Re-apply N previously undone painting batches.",
            "inputSchema": {
                "type": "object",
                "properties": { "count": { "type": "integer", "minimum": 1 } }
            }
        },
        {
            "name": "studio_sample",
            "description": "Sample the composited #rrggbb color at grid coordinate (x, y) from the live canvas.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "x": { "type": "number" },
                    "y": { "type": "number" }
                },
                "required": ["x", "y"]
            }
        },
        {
            "name": "studio_status",
            "description": "Return compact canvas status, live browser viewer URL, layers, and stroke/byte counts.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "exact": { "type": "boolean", "description": "Serialize the active revision to include exact_bytes." }
                }
            }
        },
        {
            "name": "studio_export",
            "description": "Export the current canvas revision as a valid native v6 .rm file.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "output": { "type": "string", "description": "Destination .rm file path." }
                },
                "required": ["output"]
            }
        }
    ])
}
