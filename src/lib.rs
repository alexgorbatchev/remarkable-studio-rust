//! Real-time, token-efficient native reMarkable ink painting studio.
//!
//! Combines a compact line-based painting DSL (`0..1000` top-left grid coordinates, sticky brush
//! state, and seamless painterly fills), an append-only JSONL stroke journal with undo/redo and
//! timelapse replay, calibrated native Paper Pro `.rm` synthesis/rendering, a live local WebSocket
//! browser viewer, a CLI client, and a standard MCP JSON-RPC 2.0 server.
//!
//! # Quick Start
//!
//! ```no_run
//! use remarkable_ink::{CanvasProfile, Orientation};
//! use remarkable_studio::{StudioRenderer, StudioSession, ViewMode, ViewOptions};
//!
//! # fn main() -> remarkable_studio::Result<()> {
//! let dir = std::env::temp_dir().join("remarkable-studio-doc-example");
//! let mut session = StudioSession::open_or_create(
//!     &dir,
//!     CanvasProfile::PaperPro,
//!     Orientation::Portrait,
//!     "Sunset Study",
//! )?;
//! let receipt = session.paint(
//!     "use paintbrush w=40 layer=sky\n\
//!      grad 0,0 1000,600 #4b7a82 #f2b46d\n\
//!      oval 650,420 90,90 #f7cf78 #fff1b8",
//! )?;
//! assert!(receipt.strokes_added > 0);
//!
//! let mut renderer = StudioRenderer::new();
//! let preview = renderer.render_view(
//!     &session,
//!     &ViewOptions {
//!         mode: ViewMode::Full,
//!         max_dim: 512,
//!         grid: true,
//!         ..ViewOptions::default()
//!     },
//! )?;
//! assert_eq!(&preview.png[..8], b"\x89PNG\r\n\x1a\n");
//! let rm_bytes = session.to_rm_bytes()?;
//! assert!(!rm_bytes.is_empty());
//! # Ok(())
//! # }
//! ```

pub mod cli;
pub mod dsl;
pub mod error;
pub mod journal;
pub mod mcp;
pub mod render;
pub mod server;
pub mod session;
pub(crate) mod union;

pub use dsl::{
    BrushState, ClipInset, ClipRegion, CompiledBatch, GRID_WIDTH, GridBounds, GridSpace,
    LayerDirective, LayeredStroke, compile_dsl, parse_hex_color,
};
pub use error::{Error, Result};
pub use journal::{Journal, JournalEntry, SessionMeta};
pub use mcp::{McpHandler, run_mcp_stdio};
pub use render::{
    DEFAULT_CROP_MAX_DIM, DEFAULT_FULL_MAX_DIM, RenderedFrame, SheetTile, StudioRenderer, ViewMode,
    ViewOptions, ViewOutput,
};
pub use server::{
    CountRequest, EndpointFile, LiveEvent, PaintRequest, PaintResponse, RenderQuery, RunningServer,
    SampleQuery, SampleResponse, StudioState, build_router, probe_live_server, remote_paint,
    remote_undo_redo, spawn_server,
};
pub use session::{LayerSummary, PaintReceipt, RevisionSummary, SessionStatus, StudioSession};
