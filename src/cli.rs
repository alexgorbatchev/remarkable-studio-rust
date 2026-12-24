//! Clap CLI interface for `remarkable-studio`.

use std::io::Read;
use std::path::PathBuf;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use clap::{Parser, Subcommand, ValueEnum};
use remarkable_ink::{CanvasProfile, Orientation};

use crate::error::{Error, Result};
use crate::mcp::{McpHandler, run_mcp_stdio};
use crate::render::{
    DEFAULT_CROP_MAX_DIM, DEFAULT_FULL_MAX_DIM, SheetTile, StudioRenderer, ViewMode, ViewOptions,
};
use crate::server::{
    PaintRequest, probe_live_server, remote_paint, remote_undo_redo, spawn_server,
};
use crate::session::StudioSession;

/// Real-time token-efficient native reMarkable ink painting studio.
#[derive(Debug, Parser)]
#[command(name = "remarkable-studio", version, about)]
pub struct Cli {
    /// Session directory storing `journal.jsonl` and live endpoint metadata.
    #[arg(long, short = 's', global = true, default_value = ".remarkable-studio")]
    pub session: PathBuf,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum ProfileArg {
    #[value(name = "paper-pro")]
    PaperPro,
    #[value(name = "paper-pro-move")]
    PaperProMove,
    #[value(name = "remarkable2")]
    Remarkable2,
}

impl From<ProfileArg> for CanvasProfile {
    fn from(v: ProfileArg) -> Self {
        match v {
            ProfileArg::PaperPro => Self::PaperPro,
            ProfileArg::PaperProMove => Self::PaperProMove,
            ProfileArg::Remarkable2 => Self::Remarkable2,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum OrientationArg {
    Portrait,
    Landscape,
}

impl From<OrientationArg> for Orientation {
    fn from(v: OrientationArg) -> Self {
        match v {
            OrientationArg::Portrait => Self::Portrait,
            OrientationArg::Landscape => Self::Landscape,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start the live local studio server and real-time browser canvas viewer.
    Serve {
        /// Hardware canvas profile (used when initializing a new session).
        #[arg(long, value_enum, default_value = "paper-pro")]
        profile: ProfileArg,
        /// Page orientation (used when initializing a new session).
        #[arg(long, value_enum, default_value = "portrait")]
        orientation: OrientationArg,
        /// Canvas title displayed in the live viewer.
        #[arg(long, default_value = "Untitled Canvas")]
        title: String,
        /// Local TCP port to listen on (`0` picks an ephemeral port).
        #[arg(long, short = 'p', default_value_t = 3845)]
        port: u16,
    },
    /// Apply a compact painting DSL batch to the live server (or offline session journal).
    Paint {
        /// Inline painting DSL script (reads stdin when both `--dsl` and `--file` are omitted).
        #[arg(long)]
        dsl: Option<String>,
        /// File containing painting DSL commands.
        #[arg(long, short = 'f')]
        file: Option<PathBuf>,
        /// Hardware profile if initializing a brand-new offline session.
        #[arg(long, value_enum, default_value = "paper-pro")]
        profile: ProfileArg,
        /// Orientation if initializing a brand-new offline session.
        #[arg(long, value_enum, default_value = "portrait")]
        orientation: OrientationArg,
        /// Preview mode to save after painting (`none`, `full`, `auto`, `crop:x,y,w,h`).
        #[arg(long, default_value = "none")]
        view: String,
        /// Overlay numbered `0..1000` coordinate grid on the saved preview PNG.
        #[arg(long)]
        grid: bool,
        /// Longest edge in pixels for the saved preview PNG.
        #[arg(long)]
        max_dim: Option<u32>,
        /// Destination PNG path when `--view` is not `none`.
        #[arg(long, short = 'o')]
        out: Option<PathBuf>,
    },
    /// Render a token-efficient PNG preview or timelapse frame from the session.
    View {
        /// Framing mode (`full`, `auto`, or `crop:x,y,w,h`).
        #[arg(long, default_value = "full")]
        mode: String,
        /// Overlay numbered `0..1000` coordinate grid.
        #[arg(long)]
        grid: bool,
        /// Longest output edge in pixels.
        #[arg(long)]
        max_dim: Option<u32>,
        /// Optional historical revision number for timelapse inspection.
        #[arg(long)]
        rev: Option<usize>,
        /// Isolate one layer by name.
        #[arg(long)]
        layer: Option<String>,
        /// Reference image path rendered side-by-side at matching canvas coordinates (sight-size grid).
        #[arg(long)]
        compare: Option<PathBuf>,
        /// Desaturate the side-by-side reference panel to neutral grayscale for value matching.
        #[arg(long)]
        grayscale: bool,
        /// Include a 3rd signed luminance-error heatmap panel (blue = too bright, red = too dark) with `--compare`.
        #[arg(long)]
        diff: bool,
        /// Multi-crop contact sheet spec (semicolon-separated tiles, e.g. `full;crest:180,40,380,320;fuji:500,360,260,210`).
        #[arg(long)]
        sheet: Option<String>,
        /// Destination PNG path.
        #[arg(long, short = 'o')]
        output: PathBuf,
    },
    /// Sample `#rrggbb` colors from the live canvas at one or more `x,y` grid coordinates.
    Sample {
        /// One or more `x,y` grid coordinates (`0..1000` X scale).
        #[arg(required = true)]
        points: Vec<String>,
    },
    /// Roll back the last N painting batches.
    Undo {
        #[arg(default_value_t = 1)]
        count: usize,
    },
    /// Re-apply N previously undone painting batches.
    Redo {
        #[arg(default_value_t = 1)]
        count: usize,
    },
    /// Export the active (or specified) revision to a native v6 `.rm` file.
    Export {
        /// Destination `.rm` file path.
        #[arg(long, short = 'o')]
        output: PathBuf,
        /// Optional historical revision number.
        #[arg(long)]
        rev: Option<usize>,
    },
    /// Print session status, live viewer URL (if running), and layer summary.
    Status {
        /// Serialize the active revision to report the exact v6 `.rm` byte count.
        #[arg(long)]
        exact: bool,
    },
    /// Run a standard MCP JSON-RPC 2.0 server over stdio with a live browser viewer.
    Mcp {
        /// Hardware canvas profile (used when initializing a new session).
        #[arg(long, value_enum, default_value = "paper-pro")]
        profile: ProfileArg,
        /// Page orientation (used when initializing a new session).
        #[arg(long, value_enum, default_value = "portrait")]
        orientation: OrientationArg,
        /// Canvas title displayed in the live viewer.
        #[arg(long, default_value = "MCP Live Canvas")]
        title: String,
        /// Local port for the watchable live browser viewer (`0` picks an ephemeral port).
        #[arg(long, default_value_t = 0)]
        port: u16,
    },
}

/// Runs a parsed [`Cli`] command and returns concise output text for stdout.
pub async fn run_cli(cli: Cli) -> Result<String> {
    let session_dir = cli.session;
    match cli.command {
        Command::Serve {
            profile,
            orientation,
            title,
            port,
        } => {
            let session = StudioSession::open_or_create(
                &session_dir,
                profile.into(),
                orientation.into(),
                title,
            )?;
            let server = spawn_server(session, port).await?;
            println!("viewer: {}", server.url);
            println!("session: {}", session_dir.display());
            let _ = tokio::signal::ctrl_c().await;
            server.shutdown().await;
            Ok(String::new())
        }
        Command::Paint {
            dsl,
            file,
            profile,
            orientation,
            view,
            grid,
            max_dim,
            out,
        } => {
            let script = if let Some(inline) = dsl {
                inline
            } else if let Some(path) = file {
                std::fs::read_to_string(path)?
            } else {
                let mut buf = String::new();
                std::io::stdin().read_to_string(&mut buf)?;
                buf
            };

            if let Some(base_url) = probe_live_server(&session_dir).await {
                let resp = remote_paint(
                    &base_url,
                    &PaintRequest {
                        dsl: script,
                        view: Some(view.clone()),
                        grid,
                        max_dim,
                    },
                )
                .await?;
                if let (Some(b64), Some(out_path)) = (resp.png_base64.as_deref(), out.as_deref()) {
                    let bytes = BASE64
                        .decode(b64)
                        .map_err(|e| Error::Png(format!("decode base64 png: {e}")))?;
                    if let Some(parent) = out_path.parent()
                        && !parent.as_os_str().is_empty()
                    {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(out_path, bytes)?;
                }
                return Ok(resp.line);
            }

            let mut session = StudioSession::open_or_create(
                &session_dir,
                profile.into(),
                orientation.into(),
                "Studio Canvas",
            )?;
            let receipt = session.paint(&script)?;
            if !view.eq_ignore_ascii_case("none")
                && let Some(out_path) = out.as_deref()
            {
                let mode = ViewMode::parse(&view)?;
                let default_dim = match mode {
                    ViewMode::Full => DEFAULT_FULL_MAX_DIM,
                    ViewMode::Auto | ViewMode::Crop(_) => DEFAULT_CROP_MAX_DIM,
                };
                let mut renderer = StudioRenderer::new();
                let rendered = renderer.render_view(
                    &session,
                    &ViewOptions {
                        mode,
                        max_dim: max_dim.unwrap_or(default_dim),
                        grid,
                        rev: Some(receipt.rev),
                        layer: None,
                        ..ViewOptions::default()
                    },
                )?;
                if let Some(parent) = out_path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(out_path, rendered.png)?;
            }
            Ok(receipt.compact_line())
        }
        Command::View {
            mode,
            grid,
            max_dim,
            rev,
            layer,
            compare,
            grayscale,
            diff,
            sheet,
            output,
        } => {
            let session = StudioSession::open(&session_dir)?;
            let mut renderer = StudioRenderer::new();
            let rendered = if let Some(spec) = sheet.as_deref() {
                let tiles = SheetTile::parse_spec(spec)?;
                renderer.render_contact_sheet(
                    &session,
                    &tiles,
                    max_dim.unwrap_or(DEFAULT_CROP_MAX_DIM),
                    grid,
                    rev,
                    layer.as_deref(),
                )?
            } else {
                let parsed_mode = ViewMode::parse(&mode)?;
                let default_dim = match parsed_mode {
                    ViewMode::Full => DEFAULT_FULL_MAX_DIM,
                    ViewMode::Auto | ViewMode::Crop(_) => DEFAULT_CROP_MAX_DIM,
                };
                renderer.render_view(
                    &session,
                    &ViewOptions {
                        mode: parsed_mode,
                        max_dim: max_dim.unwrap_or(default_dim),
                        grid,
                        rev,
                        layer,
                        compare,
                        grayscale,
                        diff,
                    },
                )?
            };
            if let Some(parent) = output.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&output, &rendered.png)?;
            let mae_suffix = rendered
                .luma_mae
                .map(|m| format!(" luma_mae={m:.2}"))
                .unwrap_or_default();
            Ok(format!(
                "wrote {} (rev={} {}x{} {} bytes{mae_suffix})",
                output.display(),
                rendered.rev,
                rendered.width,
                rendered.height,
                rendered.png.len()
            ))
        }
        Command::Sample { points } => {
            let session = StudioSession::open(&session_dir)?;
            let mut renderer = StudioRenderer::new();
            let mut lines = Vec::with_capacity(points.len());
            for raw in points {
                let (xs, ys) = raw.split_once(',').ok_or_else(|| {
                    Error::InvalidArgument(format!("invalid point '{raw}' (expected x,y)"))
                })?;
                let x: f32 = xs
                    .parse()
                    .map_err(|_| Error::InvalidArgument(format!("invalid x '{xs}'")))?;
                let y: f32 = ys
                    .parse()
                    .map_err(|_| Error::InvalidArgument(format!("invalid y '{ys}'")))?;
                let hex = renderer.sample_hex(&session, session.rev(), x, y)?;
                lines.push(format!("{x:.0},{y:.0} {hex}"));
            }
            Ok(lines.join("\n"))
        }
        Command::Undo { count } => {
            if let Some(base_url) = probe_live_server(&session_dir).await {
                let resp = remote_undo_redo(&base_url, "undo", count).await?;
                return Ok(resp.line);
            }
            let mut session = StudioSession::open(&session_dir)?;
            let receipt = session.undo(count)?;
            Ok(receipt.compact_line())
        }
        Command::Redo { count } => {
            if let Some(base_url) = probe_live_server(&session_dir).await {
                let resp = remote_undo_redo(&base_url, "redo", count).await?;
                return Ok(resp.line);
            }
            let mut session = StudioSession::open(&session_dir)?;
            let receipt = session.redo(count)?;
            Ok(receipt.compact_line())
        }
        Command::Export { output, rev } => {
            let session = StudioSession::open(&session_dir)?;
            let target_rev = rev.unwrap_or_else(|| session.rev());
            let bytes = session.to_rm_bytes_at(target_rev)?;
            if let Some(parent) = output.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&output, &bytes)?;
            Ok(format!(
                "exported {} (rev={} {} bytes)",
                output.display(),
                target_rev,
                bytes.len()
            ))
        }
        Command::Status { exact } => {
            let live_url = probe_live_server(&session_dir).await;
            let session = StudioSession::open(&session_dir)?;
            let st = if exact {
                session.status_exact()?
            } else {
                session.status()
            };
            let byte_text = match st.exact_bytes {
                Some(exact_b) => format!("exact={exact_b} bytes (~{} est)", st.estimated_bytes),
                None => format!("~{} bytes", st.estimated_bytes),
            };
            let mut lines = vec![
                format!("title: {}", st.title),
                format!("profile: {:?} ({:?})", st.profile, st.orientation),
                format!("grid: {:.0}x{:.1}", st.grid_width, st.grid_height),
                format!(
                    "rev: {} (redo={}) strokes={} points={} {byte_text}",
                    st.rev, st.max_redo, st.total_strokes, st.total_points
                ),
                format!("active_layer: {}", st.active_layer),
            ];
            if let Some(url) = live_url {
                lines.push(format!("viewer: {url}"));
            }
            for layer in st.layers {
                lines.push(format!(
                    "layer {}: visible={} strokes={} points={} ~{} bytes",
                    layer.name, layer.visible, layer.strokes, layer.points, layer.estimated_bytes
                ));
            }
            Ok(lines.join("\n"))
        }
        Command::Mcp {
            profile,
            orientation,
            title,
            port,
        } => {
            let session = StudioSession::open_or_create(
                &session_dir,
                profile.into(),
                orientation.into(),
                title,
            )?;
            let server = spawn_server(session, port).await?;
            eprintln!("remarkable-studio live viewer: {}", server.url);
            let handler = McpHandler::new(server.state.clone(), Some(server.url.clone()));
            let stdin = std::io::stdin();
            let stdout = std::io::stdout();
            run_mcp_stdio(&handler, stdin.lock(), stdout.lock()).await?;
            server.shutdown().await;
            Ok(String::new())
        }
    }
}
