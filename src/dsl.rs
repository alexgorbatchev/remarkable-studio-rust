//! Token-efficient line-based painting DSL with sticky brush state and seamless painterly fills.
//!
//! Coordinates operate on a normalized top-left grid where X spans `0..1000` across the page width
//! and Y spans `0..grid_height` proportionally (`0..1333.3` on portrait Paper Pro and rM2,
//! `0..1777.8` on portrait Paper Pro Move, `0..750` on landscape Paper Pro).

use std::f32::consts::PI;

use remarkable_ink::{
    BrushConfig, BrushTool, CanvasDimensions, CanvasProfile, DynamicsCurve, InkColor, JitterConfig,
    NamedColor, Orientation, Rgba, SeededRng, SynthesizedStroke, TaperEnvelope, Vec2,
    sample_catmull_rom,
};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// Normalized grid width across all profiles and orientations.
pub const GRID_WIDTH: f32 = 1000.0;

/// Axis-aligned bounding box in normalized grid coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GridBounds {
    pub min_x: f32,
    pub min_y: f32,
    pub max_x: f32,
    pub max_y: f32,
}

impl GridBounds {
    /// Creates bounds from a single point padded by `pad`.
    pub fn from_point(x: f32, y: f32, pad: f32) -> Self {
        Self {
            min_x: x - pad,
            min_y: y - pad,
            max_x: x + pad,
            max_y: y + pad,
        }
    }

    /// Expands bounds to include `(x, y)` with stroke radius padding `pad`.
    pub fn expand_point(&mut self, x: f32, y: f32, pad: f32) {
        self.min_x = self.min_x.min(x - pad);
        self.min_y = self.min_y.min(y - pad);
        self.max_x = self.max_x.max(x + pad);
        self.max_y = self.max_y.max(y + pad);
    }

    /// Merges another bounding box into this one.
    pub fn merge(&mut self, other: Self) {
        self.min_x = self.min_x.min(other.min_x);
        self.min_y = self.min_y.min(other.min_y);
        self.max_x = self.max_x.max(other.max_x);
        self.max_y = self.max_y.max(other.max_y);
    }

    /// Clamps bounds to `[0..GRID_WIDTH] x [0..grid_height]`.
    pub fn clamp(self, grid_height: f32) -> Self {
        Self {
            min_x: self.min_x.clamp(0.0, GRID_WIDTH),
            min_y: self.min_y.clamp(0.0, grid_height),
            max_x: self.max_x.clamp(0.0, GRID_WIDTH),
            max_y: self.max_y.clamp(0.0, grid_height),
        }
    }

    /// Width of the bounding box.
    pub fn width(self) -> f32 {
        (self.max_x - self.min_x).max(0.0)
    }

    /// Height of the bounding box.
    pub fn height(self) -> f32 {
        (self.max_y - self.min_y).max(0.0)
    }
}

/// Coordinate mapping between normalized `0..1000` grid space and native `.rm` space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridSpace {
    pub profile: CanvasProfile,
    pub orientation: Orientation,
    pub canvas: CanvasDimensions,
    pub grid_height: f32,
    pub native_per_grid: f32,
}

impl GridSpace {
    /// Builds a grid coordinate mapper for `profile` and `orientation`.
    pub fn new(profile: CanvasProfile, orientation: Orientation) -> Self {
        let canvas = profile.dimensions(orientation);
        let native_per_grid = canvas.width / GRID_WIDTH;
        let grid_height = canvas.height / native_per_grid;
        Self {
            profile,
            orientation,
            canvas,
            grid_height,
            native_per_grid,
        }
    }

    /// Converts a grid coordinate `(gx, gy)` to native `.rm` coordinates, clamped to the canvas.
    pub fn to_native(&self, gx: f32, gy: f32) -> Vec2 {
        let top_left_x = (gx * self.native_per_grid).clamp(0.0, self.canvas.width);
        let top_left_y = (gy * self.native_per_grid).clamp(0.0, self.canvas.height);
        self.canvas
            .clamp(self.canvas.top_left_to_native(top_left_x, top_left_y))
    }

    /// Converts a grid stroke width into native `.rm` stroke width.
    pub fn width_to_native(&self, gw: f32) -> f32 {
        (gw * self.native_per_grid).clamp(0.6, 120.0)
    }
}

/// Sticky brush state carried across lines in a painting session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BrushState {
    pub tool: BrushTool,
    pub color: InkColor,
    /// Width in normalized grid units (`0..1000` scale).
    pub width: f32,
    /// Minimum endpoint width scale (`0.05..=1.0`).
    pub taper: f32,
    /// Peak stylus pressure (`0.1..=1.0`).
    pub pressure: f32,
    /// Active destination layer name.
    pub layer: String,
}

impl Default for BrushState {
    fn default() -> Self {
        Self {
            tool: BrushTool::Paintbrush,
            color: InkColor::Rgba(Rgba::new(28, 24, 22, 254)),
            width: 14.0,
            taper: 0.25,
            pressure: 0.92,
            layer: "main".to_string(),
        }
    }
}

/// Layer mutation produced by a `layer` DSL directive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayerDirective {
    Select(String),
    SetVisible { name: String, visible: bool },
    Clear(String),
    MoveTop(String),
    MoveBottom(String),
}

/// A synthesized stroke tagged with its destination layer name.
#[derive(Clone, Debug, PartialEq)]
pub struct LayeredStroke {
    pub layer: String,
    pub stroke: SynthesizedStroke,
}

/// Result of compiling one DSL batch into native `.rm` strokes and layer directives.
#[derive(Clone, Debug)]
pub struct CompiledBatch {
    pub strokes: Vec<LayeredStroke>,
    pub directives: Vec<LayerDirective>,
    pub bounds: Option<GridBounds>,
    pub final_state: BrushState,
    pub undo_steps: usize,
    pub redo_steps: usize,
}

/// Parses and synthesizes a compact painting DSL script into native `.rm` strokes.
pub fn compile_dsl(
    script: &str,
    space: GridSpace,
    initial_state: &BrushState,
    base_seed: u64,
) -> Result<CompiledBatch> {
    let mut state = initial_state.clone();
    let mut strokes = Vec::new();
    let mut directives = Vec::new();
    let mut bounds: Option<GridBounds> = None;
    let mut undo_steps = 0usize;
    let mut redo_steps = 0usize;
    let mut salt = base_seed
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(1);

    for (line_idx, raw_line) in script.lines().enumerate() {
        let line_no = line_idx + 1;
        let stripped = strip_comment(raw_line).trim();
        if stripped.is_empty() {
            continue;
        }
        for stmt in stripped.split(';') {
            let stmt = stmt.trim();
            if stmt.is_empty() {
                continue;
            }
            let tokens: Vec<&str> = stmt.split_whitespace().collect();
            if tokens.is_empty() {
                continue;
            }
            let cmd = tokens[0].to_ascii_lowercase();
            let args = &tokens[1..];

            match cmd.as_str() {
                "use" => {
                    let prev_layer = state.layer.clone();
                    apply_brush_tokens(args, &mut state, line_no)?;
                    if state.layer != prev_layer {
                        directives.push(LayerDirective::Select(state.layer.clone()));
                    }
                }
                "layer" => {
                    if args.is_empty() {
                        return Err(Error::Dsl {
                            line: line_no,
                            message: "layer requires a layer name".to_string(),
                        });
                    }
                    let name = args[0].to_string();
                    if args.len() == 1 {
                        state.layer = name.clone();
                        directives.push(LayerDirective::Select(name));
                    } else {
                        match args[1].to_ascii_lowercase().as_str() {
                            "show" => {
                                directives.push(LayerDirective::SetVisible {
                                    name,
                                    visible: true,
                                });
                            }
                            "hide" => {
                                directives.push(LayerDirective::SetVisible {
                                    name,
                                    visible: false,
                                });
                            }
                            "clear" => {
                                directives.push(LayerDirective::Clear(name));
                            }
                            "top" => {
                                directives.push(LayerDirective::MoveTop(name));
                            }
                            "bottom" => {
                                directives.push(LayerDirective::MoveBottom(name));
                            }
                            other => {
                                return Err(Error::Dsl {
                                    line: line_no,
                                    message: format!(
                                        "unknown layer action '{other}' (expected show|hide|clear|top|bottom)"
                                    ),
                                });
                            }
                        }
                    }
                }
                "undo" => {
                    let n = if let Some(tok) = args.first() {
                        tok.parse::<usize>().map_err(|_| Error::Dsl {
                            line: line_no,
                            message: format!("invalid undo count '{tok}'"),
                        })?
                    } else {
                        1
                    };
                    undo_steps = undo_steps.saturating_add(n.max(1));
                }
                "redo" => {
                    let n = if let Some(tok) = args.first() {
                        tok.parse::<usize>().map_err(|_| Error::Dsl {
                            line: line_no,
                            message: format!("invalid redo count '{tok}'"),
                        })?
                    } else {
                        1
                    };
                    redo_steps = redo_steps.saturating_add(n.max(1));
                }
                "s" | "spline" | "l" | "line" => {
                    let smooth = cmd == "s" || cmd == "spline";
                    let mut local = state.clone();
                    let mut pts = Vec::new();
                    for &tok in args {
                        if let Some(p) = try_parse_point(tok) {
                            pts.push(p);
                        } else {
                            apply_brush_tokens(&[tok], &mut local, line_no)?;
                        }
                    }
                    if pts.len() < 2 {
                        return Err(Error::Dsl {
                            line: line_no,
                            message: format!("{cmd} requires at least two x,y points"),
                        });
                    }
                    let built = synthesize_grid_stroke(
                        &pts,
                        smooth,
                        &local,
                        space,
                        false,
                        &mut salt,
                        &mut bounds,
                    )?;
                    strokes.push(LayeredStroke {
                        layer: local.layer,
                        stroke: built,
                    });
                }
                "dot" | "dab" => {
                    let mut local = state.clone();
                    let mut center: Option<(f32, f32)> = None;
                    let mut radius: Option<f32> = None;
                    for &tok in args {
                        if let Some(val) = tok.strip_prefix("r=") {
                            radius = Some(parse_f32(val, line_no, "r")?);
                        } else if let Some(p) = try_parse_point(tok) {
                            center = Some(p);
                        } else {
                            apply_brush_tokens(&[tok], &mut local, line_no)?;
                        }
                    }
                    let (cx, cy) = center.ok_or_else(|| Error::Dsl {
                        line: line_no,
                        message: "dot requires an x,y coordinate".to_string(),
                    })?;
                    let r = radius.unwrap_or((local.width * 0.35).max(1.2));
                    let pts = vec![(cx - r, cy), (cx, cy), (cx + r, cy)];
                    let mut dot_state = local.clone();
                    dot_state.taper = dot_state.taper.max(0.45);
                    let built = synthesize_grid_stroke(
                        &pts,
                        false,
                        &dot_state,
                        space,
                        false,
                        &mut salt,
                        &mut bounds,
                    )?;
                    strokes.push(LayeredStroke {
                        layer: local.layer,
                        stroke: built,
                    });
                }
                "arc" => {
                    let mut local = state.clone();
                    let mut pts = Vec::new();
                    let mut r_opt: Option<f32> = None;
                    for &tok in args {
                        if let Some(p) = try_parse_point(tok) {
                            pts.push(p);
                        } else if let Ok(v) = tok.parse::<f32>() {
                            r_opt = Some(v);
                        } else {
                            apply_brush_tokens(&[tok], &mut local, line_no)?;
                        }
                    }
                    if pts.len() < 2 {
                        return Err(Error::Dsl {
                            line: line_no,
                            message: "arc expects cx,cy radius start_deg,end_deg".to_string(),
                        });
                    }
                    let (cx, cy) = pts[0];
                    let (a0, a1) = pts[1];
                    let r = r_opt.ok_or_else(|| Error::Dsl {
                        line: line_no,
                        message: "arc requires a numeric radius".to_string(),
                    })?;
                    if r <= 0.0 {
                        return Err(Error::Dsl {
                            line: line_no,
                            message: "arc radius must be positive".to_string(),
                        });
                    }
                    let steps = (((a1 - a0).abs() / 8.0).ceil() as usize).clamp(4, 64);
                    let mut arc_pts = Vec::with_capacity(steps + 1);
                    for i in 0..=steps {
                        let deg = a0 + (a1 - a0) * (i as f32 / steps as f32);
                        let rad = deg.to_radians();
                        arc_pts.push((cx + rad.cos() * r, cy + rad.sin() * r));
                    }
                    let built = synthesize_grid_stroke(
                        &arc_pts,
                        false,
                        &local,
                        space,
                        false,
                        &mut salt,
                        &mut bounds,
                    )?;
                    strokes.push(LayeredStroke {
                        layer: local.layer,
                        stroke: built,
                    });
                }
                "grad" | "wash" => {
                    emit_gradient_fill(
                        args,
                        &state,
                        space,
                        line_no,
                        &mut salt,
                        &mut strokes,
                        &mut bounds,
                    )?;
                }
                "oval" | "sfumato" => {
                    emit_oval_fill(
                        args,
                        &state,
                        space,
                        line_no,
                        &mut salt,
                        &mut strokes,
                        &mut bounds,
                    )?;
                }
                "poly" | "fill" => {
                    emit_poly_fill(
                        args,
                        &state,
                        space,
                        line_no,
                        &mut salt,
                        &mut strokes,
                        &mut bounds,
                    )?;
                }
                "glaze" | "air" => {
                    emit_glaze_stroke(
                        args,
                        &state,
                        space,
                        line_no,
                        &mut salt,
                        &mut strokes,
                        &mut bounds,
                    )?;
                }
                "blob" | "shape" => {
                    emit_blob_fill(
                        args,
                        &state,
                        space,
                        line_no,
                        &mut salt,
                        &mut strokes,
                        &mut bounds,
                    )?;
                }
                "hatch" | "shade" => {
                    emit_hatch_fill(
                        args,
                        &state,
                        space,
                        line_no,
                        &mut salt,
                        &mut strokes,
                        &mut bounds,
                    )?;
                }
                other => {
                    return Err(Error::Dsl {
                        line: line_no,
                        message: format!("unknown command '{other}'"),
                    });
                }
            }
        }
    }

    Ok(CompiledBatch {
        strokes,
        directives,
        bounds: bounds.map(|b| b.clamp(space.grid_height)),
        final_state: state,
        undo_steps,
        redo_steps,
    })
}

fn strip_comment(line: &str) -> &str {
    // Allow `#hex` color tokens by only treating `#` as a comment when it opens a line
    // (after leading whitespace) and is not a hex color literal, or `//` anywhere.
    let line = line.trim_start();
    let bytes = line.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        if bytes[i] == b'#' {
            let at_start = i == 0;
            let next_is_hex = bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit);
            if at_start && !next_is_hex {
                return "";
            }
        }
    }
    line
}

fn apply_brush_tokens(tokens: &[&str], state: &mut BrushState, line_no: usize) -> Result<()> {
    for &tok in tokens {
        if let Some(val) = tok.strip_prefix("w=") {
            let w = parse_f32(val, line_no, "w")?;
            if w <= 0.0 || w > 300.0 {
                return Err(Error::Dsl {
                    line: line_no,
                    message: format!("width w={w} out of range (0..=300)"),
                });
            }
            state.width = w;
        } else if let Some(val) = tok.strip_prefix("t=") {
            let t = parse_f32(val, line_no, "t")?;
            state.taper = t.clamp(0.05, 1.0);
        } else if let Some(val) = tok.strip_prefix("p=") {
            let p = parse_f32(val, line_no, "p")?;
            state.pressure = p.clamp(0.1, 1.0);
        } else if let Some(val) = tok.strip_prefix("layer=") {
            if val.is_empty() {
                return Err(Error::Dsl {
                    line: line_no,
                    message: "layer= cannot be empty".to_string(),
                });
            }
            state.layer = val.to_string();
        } else if tok.starts_with('#') {
            state.color = parse_hex_color(tok, line_no)?;
        } else if let Some(tool) = parse_tool(tok) {
            state.tool = tool;
        } else if let Some(color) = parse_named_color(tok) {
            state.color = InkColor::Named(color);
        } else {
            return Err(Error::Dsl {
                line: line_no,
                message: format!("unrecognized brush token '{tok}'"),
            });
        }
    }
    Ok(())
}

fn parse_f32(val: &str, line_no: usize, field: &str) -> Result<f32> {
    let parsed = val.parse::<f32>().map_err(|_| Error::Dsl {
        line: line_no,
        message: format!("invalid number '{val}' for '{field}'"),
    })?;
    if !parsed.is_finite() {
        return Err(Error::Dsl {
            line: line_no,
            message: format!("non-finite number '{val}' for '{field}'"),
        });
    }
    Ok(parsed)
}

fn try_parse_point(tok: &str) -> Option<(f32, f32)> {
    let (xs, ys) = tok.split_once(',')?;
    let x = xs.parse::<f32>().ok()?;
    let y = ys.parse::<f32>().ok()?;
    if x.is_finite() && y.is_finite() {
        Some((x, y))
    } else {
        None
    }
}

/// Parses `#rgb`, `#rrggbb`, or `#rrggbbaa` into an [`InkColor::Rgba`].
pub fn parse_hex_color(tok: &str, line_no: usize) -> Result<InkColor> {
    let hex = tok.strip_prefix('#').unwrap_or(tok);
    let (r, g, b, a) = match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok();
            let g = u8::from_str_radix(&hex[1..2], 16).ok();
            let b = u8::from_str_radix(&hex[2..3], 16).ok();
            match (r, g, b) {
                (Some(r), Some(g), Some(b)) => (r * 17, g * 17, b * 17, 254),
                _ => {
                    return Err(Error::Dsl {
                        line: line_no,
                        message: format!("invalid hex color '{tok}'"),
                    });
                }
            }
        }
        6 | 8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok();
            let g = u8::from_str_radix(&hex[2..4], 16).ok();
            let b = u8::from_str_radix(&hex[4..6], 16).ok();
            let a = if hex.len() == 8 {
                u8::from_str_radix(&hex[6..8], 16).ok()
            } else {
                Some(254)
            };
            match (r, g, b, a) {
                (Some(r), Some(g), Some(b), Some(a)) => (r, g, b, a.clamp(1, 254)),
                _ => {
                    return Err(Error::Dsl {
                        line: line_no,
                        message: format!("invalid hex color '{tok}'"),
                    });
                }
            }
        }
        _ => {
            return Err(Error::Dsl {
                line: line_no,
                message: format!("invalid hex color '{tok}' (use #rgb, #rrggbb, or #rrggbbaa)"),
            });
        }
    };
    Ok(InkColor::Rgba(Rgba::new(r, g, b, a)))
}

fn parse_tool(tok: &str) -> Option<BrushTool> {
    match tok.to_ascii_lowercase().as_str() {
        "paintbrush" | "brush" | "pb" => Some(BrushTool::Paintbrush),
        "calligraphy" | "cal" => Some(BrushTool::Calligraphy),
        "pencil" | "pen" => Some(BrushTool::Pencil),
        "mechanical-pencil" | "mech" => Some(BrushTool::MechanicalPencil),
        "fineliner" | "fine" => Some(BrushTool::Fineliner),
        "ballpoint" | "ball" => Some(BrushTool::Ballpoint),
        "marker" => Some(BrushTool::Marker),
        "highlighter" | "hi" => Some(BrushTool::Highlighter),
        "shader" | "sh" => Some(BrushTool::Shader),
        "eraser" | "er" => Some(BrushTool::Eraser),
        _ => None,
    }
}

fn parse_named_color(tok: &str) -> Option<NamedColor> {
    match tok.to_ascii_lowercase().as_str() {
        "black" => Some(NamedColor::Black),
        "gray" | "grey" => Some(NamedColor::Gray),
        "white" => Some(NamedColor::White),
        "yellow" => Some(NamedColor::Yellow),
        "green" => Some(NamedColor::Green),
        "pink" => Some(NamedColor::Pink),
        "blue" => Some(NamedColor::Blue),
        "red" => Some(NamedColor::Red),
        "cyan" => Some(NamedColor::Cyan),
        "magenta" => Some(NamedColor::Magenta),
        _ => None,
    }
}

fn color_to_rgb(color: InkColor) -> [f32; 3] {
    match color {
        InkColor::Rgba(rgba) => [f32::from(rgba.r), f32::from(rgba.g), f32::from(rgba.b)],
        InkColor::Named(named) => {
            let c = named.rgba();
            [f32::from(c.r), f32::from(c.g), f32::from(c.b)]
        }
        InkColor::Grayscale(l) => {
            let v = (l.clamp(0.0, 1.0) * 255.0).round();
            [v, v, v]
        }
    }
}

fn mix_color(a: [f32; 3], b: [f32; 3], t: f32, noise: f32) -> InkColor {
    let k = t.clamp(0.0, 1.0);
    let r = (a[0] + (b[0] - a[0]) * k + noise).round().clamp(4.0, 252.0) as u8;
    let g = (a[1] + (b[1] - a[1]) * k + noise * 0.9)
        .round()
        .clamp(4.0, 252.0) as u8;
    let bl = (a[2] + (b[2] - a[2]) * k + noise * 0.7)
        .round()
        .clamp(4.0, 252.0) as u8;
    InkColor::Rgba(Rgba::new(r, g, bl, 254))
}

fn next_salt(salt: &mut u64) -> u64 {
    *salt = salt.wrapping_add(0x9E37_79B9_7F4A_7C15);
    *salt
}

fn expand_bounds(bounds: &mut Option<GridBounds>, x: f32, y: f32, pad: f32) {
    match bounds {
        Some(b) => b.expand_point(x, y, pad),
        None => *bounds = Some(GridBounds::from_point(x, y, pad)),
    }
}

fn synthesize_grid_stroke(
    grid_pts: &[(f32, f32)],
    smooth: bool,
    state: &BrushState,
    space: GridSpace,
    constant_pressure: bool,
    salt: &mut u64,
    bounds: &mut Option<GridBounds>,
) -> Result<SynthesizedStroke> {
    let pad = state.width * 0.6;
    let mut native_pts: Vec<Vec2> = Vec::with_capacity(grid_pts.len());
    for &(gx, gy) in grid_pts {
        expand_bounds(bounds, gx, gy, pad);
        native_pts.push(space.to_native(gx, gy));
    }

    let poly = if smooth && native_pts.len() >= 3 {
        sample_catmull_rom(&native_pts, false, 0.5, 8.0)?
    } else {
        native_pts
    };

    let width_native = space.width_to_native(state.width);
    let spacing = (width_native * 0.40).clamp(2.2, 14.0);
    let pressure = if constant_pressure {
        DynamicsCurve::constant(state.pressure)
    } else {
        DynamicsCurve::bell((state.pressure * 0.45).max(0.22), state.pressure, 0.5)
    };
    let taper = if constant_pressure {
        TaperEnvelope {
            start_fraction: 0.04,
            end_fraction: 0.04,
            min_scale: state.taper.max(0.92),
            power: 1.0,
        }
    } else {
        TaperEnvelope {
            start_fraction: 0.22,
            end_fraction: 0.22,
            min_scale: state.taper,
            power: 1.1,
        }
    };
    let jitter = JitterConfig {
        position: (width_native * 0.025).min(1.2),
        width: 0.04,
        pressure: 0.03,
        coherence: 0.72,
    };

    let config = BrushConfig::preset(state.tool)
        .color(state.color)
        .base_width(width_native)
        .spacing(spacing)
        .pressure(pressure)
        .taper(taper)
        .jitter(jitter)
        .seed(next_salt(salt));

    Ok(config.synthesize_polyline(space.profile, &poly, next_salt(salt))?)
}

/// Seamless painterly rectangular gradient wash (`grad x1,y1 x2,y2 #c1 #c2 [angle=<deg>] [rows=<n>]`).
fn emit_gradient_fill(
    args: &[&str],
    base_state: &BrushState,
    space: GridSpace,
    line_no: usize,
    salt: &mut u64,
    out: &mut Vec<LayeredStroke>,
    bounds: &mut Option<GridBounds>,
) -> Result<()> {
    let mut local = base_state.clone();
    let mut pts = Vec::new();
    let mut colors = Vec::new();
    let mut angle_deg = 0.0_f32;
    let mut explicit_rows: Option<usize> = None;

    for &tok in args {
        if let Some(val) = tok
            .strip_prefix("angle=")
            .or_else(|| tok.strip_prefix("a="))
        {
            angle_deg = parse_f32(val, line_no, "angle")?;
        } else if let Some(val) = tok.strip_prefix("rows=") {
            explicit_rows = Some(val.parse::<usize>().map_err(|_| Error::Dsl {
                line: line_no,
                message: format!("invalid rows '{val}'"),
            })?);
        } else if let Some(p) = try_parse_point(tok) {
            pts.push(p);
        } else if tok.starts_with('#') {
            colors.push(parse_hex_color(tok, line_no)?);
        } else {
            apply_brush_tokens(&[tok], &mut local, line_no)?;
        }
    }

    if pts.len() < 2 {
        return Err(Error::Dsl {
            line: line_no,
            message: "grad requires two corner points x1,y1 x2,y2".to_string(),
        });
    }
    let (x0, x1) = if pts[0].0 <= pts[1].0 {
        (pts[0].0, pts[1].0)
    } else {
        (pts[1].0, pts[0].0)
    };
    let (y0, y1) = if pts[0].1 <= pts[1].1 {
        (pts[0].1, pts[1].1)
    } else {
        (pts[1].1, pts[0].1)
    };
    let rect_w = (x1 - x0).max(1.0);
    let rect_h = (y1 - y0).max(1.0);

    let c1 = colors
        .first()
        .copied()
        .map(color_to_rgb)
        .unwrap_or_else(|| color_to_rgb(local.color));
    let c2 = colors.get(1).copied().map(color_to_rgb).unwrap_or(c1);

    let brush_w = local.width.max(4.0);
    let rows = explicit_rows
        .unwrap_or_else(|| ((rect_h / (brush_w * 0.42)).ceil() as usize + 1).clamp(2, 140))
        .clamp(2, 200);
    let mut rng = SeededRng::new(next_salt(salt));
    let rad = angle_deg.to_radians();
    let tilt = rad.sin() * (rect_w * 0.12);

    let pad_x = (brush_w * 0.25).min(rect_w * 0.08);
    let gx0 = (x0 - pad_x).max(0.0);
    let gx1 = (x1 + pad_x).min(GRID_WIDTH);
    let span_x = (gx1 - gx0).max(1.0);

    for i in 0..rows {
        let t = i as f32 / (rows - 1) as f32;
        let y_base = y0 + rect_h * t;
        let segs = ((span_x / 140.0).ceil() as usize).clamp(3, 12);
        let mut row_pts = Vec::with_capacity(segs + 1);
        for s in 0..=segs {
            let u = s as f32 / segs as f32;
            let gx = gx0 + span_x * u;
            let gy =
                (y_base + (u - 0.5) * tilt + (rng.next_f32() - 0.5) * brush_w * 0.06).clamp(y0, y1);
            row_pts.push((gx, gy));
        }
        let mut stroke_state = local.clone();
        stroke_state.color = mix_color(c1, c2, t, (rng.next_f32() - 0.5) * 5.0);
        stroke_state.width = brush_w * (0.96 + rng.next_f32() * 0.08);
        stroke_state.taper = 1.0;
        let built =
            synthesize_grid_stroke(&row_pts, true, &stroke_state, space, true, salt, bounds)?;
        out.push(LayeredStroke {
            layer: local.layer.clone(),
            stroke: built,
        });
    }
    Ok(())
}

/// Smooth 3D-feathered painterly oval (`oval cx,cy rx,ry [#outer] [#inner] [rot=<deg>] [soft=<0..1>]`).
///
/// Sweeps overlapping directional brushstrokes across the rotated ellipse with continuous outer-to-inner
/// tonal shading so forms read like organic oil paint instead of concentric bullseye rings.
fn emit_oval_fill(
    args: &[&str],
    base_state: &BrushState,
    space: GridSpace,
    line_no: usize,
    salt: &mut u64,
    out: &mut Vec<LayeredStroke>,
    bounds: &mut Option<GridBounds>,
) -> Result<()> {
    let mut local = base_state.clone();
    let mut pts = Vec::new();
    let mut colors = Vec::new();
    let mut rot_deg = 0.0_f32;
    let mut soft = 0.7_f32;

    for &tok in args {
        if let Some(val) = tok.strip_prefix("rot=").or_else(|| tok.strip_prefix("a=")) {
            rot_deg = parse_f32(val, line_no, "rot")?;
        } else if let Some(val) = tok.strip_prefix("soft=") {
            soft = parse_f32(val, line_no, "soft")?.clamp(0.0, 1.0);
        } else if let Some(p) = try_parse_point(tok) {
            pts.push(p);
        } else if tok.starts_with('#') {
            colors.push(parse_hex_color(tok, line_no)?);
        } else {
            apply_brush_tokens(&[tok], &mut local, line_no)?;
        }
    }

    if pts.len() < 2 {
        return Err(Error::Dsl {
            line: line_no,
            message: "oval requires cx,cy and rx,ry".to_string(),
        });
    }
    let (cx, cy) = pts[0];
    let (rx, ry) = (pts[1].0.abs(), pts[1].1.abs());
    if rx < 1.0 || ry < 1.0 {
        return Err(Error::Dsl {
            line: line_no,
            message: "oval radii rx,ry must be >= 1".to_string(),
        });
    }

    let c_outer = colors
        .first()
        .copied()
        .map(color_to_rgb)
        .unwrap_or_else(|| color_to_rgb(local.color));
    let c_inner = colors.get(1).copied().map(color_to_rgb).unwrap_or(c_outer);

    let rad = rot_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    let to_world = |lx: f32, ly: f32| -> (f32, f32) {
        (cx + lx * cos_a - ly * sin_a, cy + lx * sin_a + ly * cos_a)
    };

    let brush_w = local.width.min(rx.min(ry) * 0.65).max(3.5);
    let step_y = (brush_w * 0.42).max(2.0);
    let rows = (((ry * 2.0) / step_y).ceil() as usize + 1).clamp(3, 120);
    let mut rng = SeededRng::new(next_salt(salt));

    // Light center shifted subtly upper-left when `soft > 0` for natural 3D volume.
    let light_u = -0.22 * soft;
    let light_v = -0.18 * soft;

    // Pass 1: Continuous horizontal-curving sweeps covering 100% of the oval without gaps.
    for i in 0..rows {
        let v = -0.96 + 1.92 * (i as f32 / (rows - 1) as f32);
        let half_u = (1.0 - v * v).max(0.02).sqrt();
        let seg_count = (((half_u * rx * 2.0) / (brush_w * 2.2)).ceil() as usize).clamp(1, 7);
        for seg in 0..seg_count {
            let u0 = -half_u + (2.0 * half_u) * (seg as f32 / seg_count as f32);
            let u1 = -half_u + (2.0 * half_u) * ((seg + 1) as f32 / seg_count as f32);
            let um = 0.5 * (u0 + u1);
            // Slight overlap with neighboring segments along the row
            let pad_u = if seg_count > 1 { 0.06 } else { 0.0 };
            let ua = (u0 - pad_u).max(-half_u);
            let ub = (u1 + pad_u).min(half_u);
            let arch = (rng.next_f32() - 0.5) * ry * 0.03;
            let row_pts = vec![
                to_world(ua * rx, v * ry),
                to_world(um * rx, v * ry + arch),
                to_world(ub * rx, v * ry),
            ];
            let dist = ((um - light_u).hypot(v - light_v) / 1.15).clamp(0.0, 1.0);
            let glow = (1.0 - dist * dist).clamp(0.0, 1.0);
            let mut stroke_state = local.clone();
            stroke_state.color = mix_color(c_outer, c_inner, glow, (rng.next_f32() - 0.5) * 5.0);
            stroke_state.width = brush_w * (0.94 + rng.next_f32() * 0.12);
            let built =
                synthesize_grid_stroke(&row_pts, true, &stroke_state, space, true, salt, bounds)?;
            out.push(LayeredStroke {
                layer: local.layer.clone(),
                stroke: built,
            });
        }
    }

    // Pass 2: Smooth perimeter edge blend (crisp opaque contour when `soft < 0.5`,
    // whisper-soft low-pressure feathered blend when `soft >= 0.5` to eliminate serrated notches).
    let rim_steps = 32usize;
    let mut rim_pts = Vec::with_capacity(rim_steps + 1);
    for i in 0..=rim_steps {
        let a = (i as f32 / rim_steps as f32) * 2.0 * PI;
        rim_pts.push(to_world(a.cos() * rx * 0.96, a.sin() * ry * 0.96));
    }
    let mut rim_state = local.clone();
    rim_state.color = mix_color(c_outer, c_inner, if soft < 0.5 { 0.15 } else { 0.22 }, 0.0);
    rim_state.width = (brush_w * 0.78).max(2.5);
    rim_state.pressure = if soft < 0.5 {
        local.pressure
    } else {
        (local.pressure * 0.42).clamp(0.18, 0.55)
    };
    let rim_stroke =
        synthesize_grid_stroke(&rim_pts, false, &rim_state, space, true, salt, bounds)?;
    out.push(LayeredStroke {
        layer: local.layer,
        stroke: rim_stroke,
    });
    Ok(())
}

/// Seamless painterly polygon fill (`poly x1,y1 x2,y2 x3,y3 ... [#c2] [angle=<deg>]`).
fn emit_poly_fill(
    args: &[&str],
    base_state: &BrushState,
    space: GridSpace,
    line_no: usize,
    salt: &mut u64,
    out: &mut Vec<LayeredStroke>,
    bounds: &mut Option<GridBounds>,
) -> Result<()> {
    let mut local = base_state.clone();
    let mut verts = Vec::new();
    let mut colors = Vec::new();
    let mut angle_deg = 0.0_f32;

    for &tok in args {
        if let Some(val) = tok
            .strip_prefix("angle=")
            .or_else(|| tok.strip_prefix("a="))
        {
            angle_deg = parse_f32(val, line_no, "angle")?;
        } else if let Some(p) = try_parse_point(tok) {
            verts.push(p);
        } else if tok.starts_with('#') {
            colors.push(parse_hex_color(tok, line_no)?);
        } else {
            apply_brush_tokens(&[tok], &mut local, line_no)?;
        }
    }

    if verts.len() < 3 {
        return Err(Error::Dsl {
            line: line_no,
            message: "poly requires at least 3 x,y vertices".to_string(),
        });
    }

    let c1 = colors
        .first()
        .copied()
        .map(color_to_rgb)
        .unwrap_or_else(|| color_to_rgb(local.color));
    let c2 = colors.get(1).copied().map(color_to_rgb).unwrap_or(c1);

    let rad = angle_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    let rot_verts: Vec<(f32, f32)> = verts
        .iter()
        .map(|&(x, y)| (x * cos_a + y * sin_a, -x * sin_a + y * cos_a))
        .collect();
    let min_ry = rot_verts.iter().map(|p| p.1).fold(f32::INFINITY, f32::min);
    let max_ry = rot_verts
        .iter()
        .map(|p| p.1)
        .fold(f32::NEG_INFINITY, f32::max);
    let span_y = (max_ry - min_ry).max(1.0);
    let brush_w = local.width.max(3.5);
    let step = (brush_w * 0.44).max(2.0);
    let rows = ((span_y / step).ceil() as usize + 1).clamp(2, 160);
    let mut rng = SeededRng::new(next_salt(salt));

    for i in 0..rows {
        let t = i as f32 / (rows - 1) as f32;
        let scan_y = min_ry + span_y * t;
        let mut xs = Vec::new();
        for idx in 0..rot_verts.len() {
            let (x0, y0) = rot_verts[idx];
            let (x1, y1) = rot_verts[(idx + 1) % rot_verts.len()];
            if (y0 <= scan_y && y1 > scan_y) || (y1 <= scan_y && y0 > scan_y) {
                let frac = (scan_y - y0) / (y1 - y0);
                xs.push(x0 + frac * (x1 - x0));
            }
        }
        xs.sort_by(f32::total_cmp);
        for &[rx0, rx1] in xs.as_chunks::<2>().0 {
            if rx1 - rx0 < 0.8 {
                continue;
            }
            let rmid = 0.5 * (rx0 + rx1);
            let to_orig = |rx: f32, ry: f32| (rx * cos_a - ry * sin_a, rx * sin_a + ry * cos_a);
            let row_pts = vec![
                to_orig(rx0, scan_y),
                to_orig(rmid, scan_y + (rng.next_f32() - 0.5) * brush_w * 0.06),
                to_orig(rx1, scan_y),
            ];
            let mut stroke_state = local.clone();
            stroke_state.color = mix_color(c1, c2, t, (rng.next_f32() - 0.5) * 5.0);
            stroke_state.width = brush_w * (0.94 + rng.next_f32() * 0.12);
            let built =
                synthesize_grid_stroke(&row_pts, true, &stroke_state, space, true, salt, bounds)?;
            out.push(LayeredStroke {
                layer: local.layer.clone(),
                stroke: built,
            });
        }
    }

    // Soft perimeter stroke so polygon silhouettes stay crisp and cohesive.
    let mut closed = verts;
    closed.push(closed[0]);
    let mut rim = local.clone();
    rim.color = mix_color(c1, c2, 0.5, 0.0);
    rim.width = (brush_w * 0.72).max(2.5);
    let rim_stroke = synthesize_grid_stroke(&closed, false, &rim, space, true, salt, bounds)?;
    out.push(LayeredStroke {
        layer: local.layer,
        stroke: rim_stroke,
    });
    Ok(())
}

/// Multi-pass coaxial Gaussian-feathered soft brush (`glaze [overrides] x1,y1 x2,y2 [...]`).
///
/// Emits three concentric passes from wide whisper-light halo to soft core so hard-edged nibs
/// blend with smooth sfumato falloff instead of stepped bands.
fn emit_glaze_stroke(
    args: &[&str],
    base_state: &BrushState,
    space: GridSpace,
    line_no: usize,
    salt: &mut u64,
    out: &mut Vec<LayeredStroke>,
    bounds: &mut Option<GridBounds>,
) -> Result<()> {
    let mut local = base_state.clone();
    let mut pts = Vec::new();
    for &tok in args {
        if let Some(p) = try_parse_point(tok) {
            pts.push(p);
        } else {
            apply_brush_tokens(&[tok], &mut local, line_no)?;
        }
    }
    if pts.len() < 2 {
        return Err(Error::Dsl {
            line: line_no,
            message: "glaze requires at least two x,y points".to_string(),
        });
    }

    // Three coaxial passes: wide whisper halo -> mid glaze -> concentrated core.
    let passes: [(f32, f32); 3] = [(1.60, 0.28), (1.10, 0.56), (0.60, 0.90)];
    for (w_mult, p_mult) in passes {
        let mut pass_state = local.clone();
        pass_state.width = (local.width * w_mult).clamp(1.2, 260.0);
        pass_state.pressure = (local.pressure * p_mult).clamp(0.10, 0.96);
        pass_state.taper = local.taper.min(0.18);
        let built = synthesize_grid_stroke(&pts, true, &pass_state, space, false, salt, bounds)?;
        out.push(LayeredStroke {
            layer: local.layer.clone(),
            stroke: built,
        });
    }
    Ok(())
}

/// Smooth closed Catmull-Rom organic shape fill with optional crisp ink outline
/// (`blob [overrides] x1,y1 x2,y2 x3,y3 ... [#c2] [angle=<deg>] [outline=#hex] [ow=<n>]`).
fn emit_blob_fill(
    args: &[&str],
    base_state: &BrushState,
    space: GridSpace,
    line_no: usize,
    salt: &mut u64,
    out: &mut Vec<LayeredStroke>,
    bounds: &mut Option<GridBounds>,
) -> Result<()> {
    let mut local = base_state.clone();
    let mut ctrl = Vec::new();
    let mut colors = Vec::new();
    let mut angle_deg = 0.0_f32;
    let mut outline_color: Option<InkColor> = None;
    let mut outline_width: Option<f32> = None;

    for &tok in args {
        if let Some(val) = tok
            .strip_prefix("angle=")
            .or_else(|| tok.strip_prefix("a="))
        {
            angle_deg = parse_f32(val, line_no, "angle")?;
        } else if let Some(val) = tok
            .strip_prefix("outline=")
            .or_else(|| tok.strip_prefix("o="))
        {
            outline_color = Some(if val.starts_with('#') {
                parse_hex_color(val, line_no)?
            } else if let Some(named) = parse_named_color(val) {
                InkColor::Named(named)
            } else {
                return Err(Error::Dsl {
                    line: line_no,
                    message: format!("invalid outline color '{val}'"),
                });
            });
        } else if let Some(val) = tok.strip_prefix("ow=") {
            outline_width = Some(parse_f32(val, line_no, "ow")?.clamp(1.0, 40.0));
        } else if let Some(p) = try_parse_point(tok) {
            ctrl.push(p);
        } else if tok.starts_with('#') {
            colors.push(parse_hex_color(tok, line_no)?);
        } else {
            apply_brush_tokens(&[tok], &mut local, line_no)?;
        }
    }

    if ctrl.len() < 3 {
        return Err(Error::Dsl {
            line: line_no,
            message: "blob requires at least 3 x,y control points".to_string(),
        });
    }

    let ctrl_vec2: Vec<Vec2> = ctrl.iter().map(|&(x, y)| Vec2::new(x, y)).collect();
    let sampled = sample_catmull_rom(&ctrl_vec2, true, 0.5, 10.0)?;
    let smooth_verts: Vec<(f32, f32)> = sampled.into_iter().map(|v| (v.x, v.y)).collect();

    let c1 = colors
        .first()
        .copied()
        .map(color_to_rgb)
        .unwrap_or_else(|| color_to_rgb(local.color));
    let c2 = colors.get(1).copied().map(color_to_rgb).unwrap_or(c1);

    let rad = angle_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    let rot_verts: Vec<(f32, f32)> = smooth_verts
        .iter()
        .map(|&(x, y)| (x * cos_a + y * sin_a, -x * sin_a + y * cos_a))
        .collect();
    let min_ry = rot_verts.iter().map(|p| p.1).fold(f32::INFINITY, f32::min);
    let max_ry = rot_verts
        .iter()
        .map(|p| p.1)
        .fold(f32::NEG_INFINITY, f32::max);
    let span_y = (max_ry - min_ry).max(1.0);
    let brush_w = local.width.max(3.5);
    let step = (brush_w * 0.44).max(2.0);
    let rows = ((span_y / step).ceil() as usize + 1).clamp(2, 160);
    let mut rng = SeededRng::new(next_salt(salt));

    for i in 0..rows {
        let t = i as f32 / (rows - 1) as f32;
        let scan_y = min_ry + span_y * t;
        let mut xs = Vec::new();
        for idx in 0..rot_verts.len() {
            let (x0, y0) = rot_verts[idx];
            let (x1, y1) = rot_verts[(idx + 1) % rot_verts.len()];
            if (y0 <= scan_y && y1 > scan_y) || (y1 <= scan_y && y0 > scan_y) {
                let frac = (scan_y - y0) / (y1 - y0);
                xs.push(x0 + frac * (x1 - x0));
            }
        }
        xs.sort_by(f32::total_cmp);
        for &[rx0, rx1] in xs.as_chunks::<2>().0 {
            if rx1 - rx0 < 0.8 {
                continue;
            }
            let rmid = 0.5 * (rx0 + rx1);
            let to_orig = |rx: f32, ry: f32| (rx * cos_a - ry * sin_a, rx * sin_a + ry * cos_a);
            let row_pts = vec![
                to_orig(rx0, scan_y),
                to_orig(rmid, scan_y + (rng.next_f32() - 0.5) * brush_w * 0.04),
                to_orig(rx1, scan_y),
            ];
            let mut stroke_state = local.clone();
            stroke_state.color = mix_color(c1, c2, t, (rng.next_f32() - 0.5) * 4.0);
            stroke_state.width = brush_w * (0.95 + rng.next_f32() * 0.10);
            let built =
                synthesize_grid_stroke(&row_pts, true, &stroke_state, space, true, salt, bounds)?;
            out.push(LayeredStroke {
                layer: local.layer.clone(),
                stroke: built,
            });
        }
    }

    let mut closed = smooth_verts;
    if let Some(&first) = closed.first() {
        closed.push(first);
    }
    if let Some(oc) = outline_color {
        let mut ink_state = local.clone();
        ink_state.tool = BrushTool::Calligraphy;
        ink_state.color = oc;
        ink_state.width = outline_width.unwrap_or(5.0);
        ink_state.pressure = 0.94;
        ink_state.taper = 0.75;
        let rim_stroke =
            synthesize_grid_stroke(&closed, false, &ink_state, space, true, salt, bounds)?;
        out.push(LayeredStroke {
            layer: local.layer,
            stroke: rim_stroke,
        });
    } else {
        let mut rim = local.clone();
        rim.color = mix_color(c1, c2, 0.5, 0.0);
        rim.width = (brush_w * 0.68).max(2.5);
        let rim_stroke = synthesize_grid_stroke(&closed, false, &rim, space, true, salt, bounds)?;
        out.push(LayeredStroke {
            layer: local.layer,
            stroke: rim_stroke,
        });
    }
    Ok(())
}

/// Clipped directional or cross-hatched graphite/charcoal/ink tonal fill
/// (`hatch [overrides] x1,y1 x2,y2 x3,y3 ... [spacing=<n>] [angle=<deg>] [cross=<deg>]`).
fn emit_hatch_fill(
    args: &[&str],
    base_state: &BrushState,
    space: GridSpace,
    line_no: usize,
    salt: &mut u64,
    out: &mut Vec<LayeredStroke>,
    bounds: &mut Option<GridBounds>,
) -> Result<()> {
    let mut local = base_state.clone();
    let mut verts = Vec::new();
    let mut angle_deg = -35.0_f32;
    let mut cross_deg: Option<f32> = None;
    let mut spacing: Option<f32> = None;

    for &tok in args {
        if let Some(val) = tok
            .strip_prefix("angle=")
            .or_else(|| tok.strip_prefix("a="))
        {
            angle_deg = parse_f32(val, line_no, "angle")?;
        } else if let Some(val) = tok.strip_prefix("cross=") {
            cross_deg = Some(parse_f32(val, line_no, "cross")?);
        } else if let Some(val) = tok
            .strip_prefix("spacing=")
            .or_else(|| tok.strip_prefix("sp="))
        {
            spacing = Some(parse_f32(val, line_no, "spacing")?.clamp(2.0, 120.0));
        } else if let Some(p) = try_parse_point(tok) {
            verts.push(p);
        } else {
            apply_brush_tokens(&[tok], &mut local, line_no)?;
        }
    }

    if verts.len() < 3 {
        return Err(Error::Dsl {
            line: line_no,
            message: "hatch requires at least 3 x,y vertices".to_string(),
        });
    }

    let step = spacing.unwrap_or((local.width * 1.35).clamp(4.0, 32.0));
    let mut angles = vec![angle_deg];
    if let Some(c) = cross_deg {
        angles.push(c);
    }
    let mut rng = SeededRng::new(next_salt(salt));

    for ang in angles {
        let rad = ang.to_radians();
        let (cos_a, sin_a) = (rad.cos(), rad.sin());
        let rot_verts: Vec<(f32, f32)> = verts
            .iter()
            .map(|&(x, y)| (x * cos_a + y * sin_a, -x * sin_a + y * cos_a))
            .collect();
        let min_ry = rot_verts.iter().map(|p| p.1).fold(f32::INFINITY, f32::min);
        let max_ry = rot_verts
            .iter()
            .map(|p| p.1)
            .fold(f32::NEG_INFINITY, f32::max);
        let span_y = (max_ry - min_ry).max(1.0);
        let rows = ((span_y / step).ceil() as usize + 1).clamp(2, 180);

        for i in 0..rows {
            let t = i as f32 / (rows - 1) as f32;
            let scan_y = min_ry + span_y * t + (rng.next_f32() - 0.5) * step * 0.22;
            let mut xs = Vec::new();
            for idx in 0..rot_verts.len() {
                let (x0, y0) = rot_verts[idx];
                let (x1, y1) = rot_verts[(idx + 1) % rot_verts.len()];
                if (y0 <= scan_y && y1 > scan_y) || (y1 <= scan_y && y0 > scan_y) {
                    let frac = (scan_y - y0) / (y1 - y0);
                    xs.push(x0 + frac * (x1 - x0));
                }
            }
            xs.sort_by(f32::total_cmp);
            for &[rx0, rx1] in xs.as_chunks::<2>().0 {
                if rx1 - rx0 < 1.5 {
                    continue;
                }
                let rmid = 0.5 * (rx0 + rx1);
                let to_orig = |rx: f32, ry: f32| (rx * cos_a - ry * sin_a, rx * sin_a + ry * cos_a);
                let arch = (rng.next_f32() - 0.5) * step * 0.35;
                let pts = vec![
                    to_orig(rx0, scan_y),
                    to_orig(rmid, scan_y + arch),
                    to_orig(rx1, scan_y),
                ];
                let built = synthesize_grid_stroke(&pts, true, &local, space, false, salt, bounds)?;
                out.push(LayeredStroke {
                    layer: local.layer.clone(),
                    stroke: built,
                });
            }
        }
    }
    Ok(())
}
