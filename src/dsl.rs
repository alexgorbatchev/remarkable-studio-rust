//! Token-efficient line-based painting DSL with sticky brush state and seamless painterly fills.
//!
//! Coordinates operate on a normalized top-left grid where X spans `0..1000` across the page width
//! and Y spans `0..grid_height` proportionally (`0..1333.3` on portrait Paper Pro and rM2,
//! `0..1777.8` on portrait Paper Pro Move, `0..750` on landscape Paper Pro).

use std::collections::BTreeMap;
use std::f32::consts::PI;

use remarkable_ink::{
    BrushConfig, BrushTool, CanvasDimensions, CanvasProfile, DynamicsCurve, InkColor, JitterConfig,
    NamedColor, Orientation, Rgba, SeededRng, SynthesizedStroke, TaperEnvelope, Vec2,
    decimate_synthesized_stroke, point_in_polygon, polyline_length, quantize_pressure,
    quantize_width, sample_catmull_rom, simplify_synthesized_stroke,
};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::union::{UnionShape, compute_union};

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

/// Active geometric clipping boundary in normalized grid coordinates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClipRegion {
    /// Axis-aligned rectangle `(min_x, min_y)..(max_x, max_y)`.
    Rect(GridBounds),
    /// Closed polygon specified by vertices in grid coordinates.
    Poly(Vec<(f32, f32)>),
}

/// Inset mode for geometric clipping boundaries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClipInset {
    /// Automatically inset by brush radius and pressure so stroke edges stop flush at the clip boundary.
    #[default]
    Auto,
    /// Fixed inset in grid units (`0.0` clips centerlines directly).
    Fixed(f32),
}

fn default_tolerance() -> f32 {
    0.35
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
    /// Curvature-preserving simplification tolerance in grid units (`0` disables simplification).
    #[serde(default = "default_tolerance")]
    pub tolerance: f32,
    /// Optional per-stroke maximum point cap (`max_pts=<n>`).
    #[serde(default)]
    pub max_points: Option<usize>,
    /// Optional longitudinal width scale stops along each stroke (`wp=0.25:1.0:0.12`).
    #[serde(default)]
    pub width_profile: Option<Vec<f32>>,
    /// Optional longitudinal pressure scale stops along each stroke (`pp=0.35:1.0:0.2`).
    #[serde(default)]
    pub pressure_profile: Option<Vec<f32>>,
    /// Optional active geometric clipping boundary (`clip` / `unclip`).
    #[serde(default)]
    pub clip: Option<ClipRegion>,
    /// Brush-aware clip inset (`inset=auto` default, `inset=0` for centerline clipping).
    #[serde(default)]
    pub clip_inset: ClipInset,
    /// Optional subtractive negative-space clip cutouts (`clip cut ...`).
    #[serde(default)]
    pub clip_cuts: Vec<ClipRegion>,
    /// Explicit constant-ink mode (`flat` / `flat=on|off`) disabling taper, bell pressure, and jitter.
    #[serde(default)]
    pub flat: bool,
    /// Reusable named compound stamps persisted across revisions (`stamp def <name> ... end`).
    #[serde(default)]
    pub stamps: BTreeMap<String, Vec<String>>,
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
            tolerance: default_tolerance(),
            max_points: None,
            width_profile: None,
            pressure_profile: None,
            clip: None,
            clip_inset: ClipInset::Auto,
            clip_cuts: Vec::new(),
            flat: false,
            stamps: BTreeMap::new(),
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

    compile_dsl_inner(
        script,
        space,
        &mut state,
        &mut salt,
        &mut strokes,
        &mut directives,
        &mut bounds,
        &mut undo_steps,
        &mut redo_steps,
        0,
    )?;

    Ok(CompiledBatch {
        strokes,
        directives,
        bounds: bounds.map(|b| b.clamp(space.grid_height)),
        final_state: state,
        undo_steps,
        redo_steps,
    })
}

#[allow(clippy::too_many_arguments)]
fn compile_dsl_inner(
    script: &str,
    space: GridSpace,
    state: &mut BrushState,
    salt: &mut u64,
    strokes: &mut Vec<LayeredStroke>,
    directives: &mut Vec<LayerDirective>,
    bounds: &mut Option<GridBounds>,
    undo_steps: &mut usize,
    redo_steps: &mut usize,
    depth: usize,
) -> Result<()> {
    if depth > 4 {
        return Err(Error::Dsl {
            line: 1,
            message: "stamp nesting depth exceeded limit (max 4)".to_string(),
        });
    }

    let mut active_stamp_def: Option<(String, Vec<String>, usize)> = None;
    let mut active_union_def: Option<(Vec<String>, Vec<String>, usize)> = None;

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

            if let Some((name, mut body, start_line)) = active_stamp_def.take() {
                let is_end = cmd == "end"
                    || (cmd == "stamp"
                        && args.first().is_some_and(|a| a.eq_ignore_ascii_case("end")));
                if is_end {
                    if body.is_empty() {
                        return Err(Error::Dsl {
                            line: start_line,
                            message: format!("stamp '{name}' body cannot be empty"),
                        });
                    }
                    state.stamps.insert(name, body);
                } else {
                    body.push(stmt.to_string());
                    active_stamp_def = Some((name, body, start_line));
                }
                continue;
            }

            if let Some((header_args, mut body, start_line)) = active_union_def.take() {
                let is_end = cmd == "end"
                    || (cmd == "union"
                        && args.first().is_some_and(|a| a.eq_ignore_ascii_case("end")));
                if is_end {
                    let arg_refs: Vec<&str> = header_args.iter().map(String::as_str).collect();
                    emit_union_block(
                        &arg_refs, &body, state, space, start_line, salt, strokes, bounds,
                    )?;
                } else {
                    body.push(stmt.to_string());
                    active_union_def = Some((header_args, body, start_line));
                }
                continue;
            }

            match cmd.as_str() {
                "use" => {
                    let prev_layer = state.layer.clone();
                    apply_brush_tokens(args, state, line_no)?;
                    if state.layer != prev_layer {
                        directives.push(LayerDirective::Select(state.layer.clone()));
                    }
                }
                "clip" => {
                    if args.is_empty() {
                        return Err(Error::Dsl {
                            line: line_no,
                            message: "clip expects x1,y1 x2,y2 | poly ... | spline ... | cut <rect|poly|spline|oval|off> | off"
                                .to_string(),
                        });
                    }
                    if args[0].eq_ignore_ascii_case("off") || args[0].eq_ignore_ascii_case("none") {
                        state.clip = None;
                        state.clip_cuts.clear();
                    } else if args[0].eq_ignore_ascii_case("cut")
                        || args[0].eq_ignore_ascii_case("sub")
                    {
                        let cut_args = &args[1..];
                        if cut_args.is_empty() {
                            return Err(Error::Dsl {
                                line: line_no,
                                message: "clip cut expects rect|poly|spline|oval|off".to_string(),
                            });
                        }
                        if cut_args[0].eq_ignore_ascii_case("off")
                            || cut_args[0].eq_ignore_ascii_case("clear")
                        {
                            state.clip_cuts.clear();
                        } else {
                            let region = parse_clip_shape(cut_args, line_no)?;
                            state.clip_cuts.push(region);
                        }
                    } else if args[0].eq_ignore_ascii_case("spline") {
                        let mut verts = Vec::new();
                        let mut inset = ClipInset::Auto;
                        for &tok in &args[1..] {
                            if let Some(val) = tok.strip_prefix("inset=") {
                                inset = parse_clip_inset(val, line_no)?;
                            } else {
                                let p = try_parse_point(tok).ok_or_else(|| Error::Dsl {
                                    line: line_no,
                                    message: format!("invalid clip spline point '{tok}'"),
                                })?;
                                verts.push(p);
                            }
                        }
                        if verts.len() < 3 {
                            return Err(Error::Dsl {
                                line: line_no,
                                message: "clip spline requires at least 3 x,y control points"
                                    .to_string(),
                            });
                        }
                        let v2: Vec<Vec2> = verts.iter().map(|&(x, y)| Vec2::new(x, y)).collect();
                        let smooth = sample_catmull_rom(&v2, true, 0.5, 4.0)?
                            .into_iter()
                            .map(|p| (p.x, p.y))
                            .collect();
                        state.clip = Some(ClipRegion::Poly(smooth));
                        state.clip_inset = inset;
                    } else if args[0].eq_ignore_ascii_case("poly") {
                        let mut verts = Vec::new();
                        let mut inset = ClipInset::Auto;
                        for &tok in &args[1..] {
                            if let Some(val) = tok.strip_prefix("inset=") {
                                inset = parse_clip_inset(val, line_no)?;
                            } else {
                                let p = try_parse_point(tok).ok_or_else(|| Error::Dsl {
                                    line: line_no,
                                    message: format!("invalid clip polygon vertex '{tok}'"),
                                })?;
                                verts.push(p);
                            }
                        }
                        if verts.len() < 3 {
                            return Err(Error::Dsl {
                                line: line_no,
                                message: "clip poly requires at least 3 x,y vertices".to_string(),
                            });
                        }
                        state.clip = Some(ClipRegion::Poly(verts));
                        state.clip_inset = inset;
                    } else {
                        let mut pts = Vec::new();
                        let mut inset = ClipInset::Auto;
                        for &tok in args {
                            if let Some(val) = tok.strip_prefix("inset=") {
                                inset = parse_clip_inset(val, line_no)?;
                            } else {
                                let p = try_parse_point(tok).ok_or_else(|| Error::Dsl {
                                    line: line_no,
                                    message: format!("invalid clip corner '{tok}'"),
                                })?;
                                pts.push(p);
                            }
                        }
                        if pts.len() < 2 {
                            return Err(Error::Dsl {
                                line: line_no,
                                message: "clip requires two corner points x1,y1 x2,y2".to_string(),
                            });
                        }
                        state.clip = Some(ClipRegion::Rect(GridBounds {
                            min_x: pts[0].0.min(pts[1].0),
                            min_y: pts[0].1.min(pts[1].1),
                            max_x: pts[0].0.max(pts[1].0),
                            max_y: pts[0].1.max(pts[1].1),
                        }));
                        state.clip_inset = inset;
                    }
                }
                "unclip" => {
                    state.clip = None;
                    state.clip_cuts.clear();
                }
                "union" => {
                    active_union_def = Some((
                        args.iter().map(|s| (*s).to_string()).collect(),
                        Vec::new(),
                        line_no,
                    ));
                }
                "stamp" => {
                    if args.is_empty() {
                        return Err(Error::Dsl {
                            line: line_no,
                            message: "stamp requires 'def <name>', 'along <spec> ...', or '<name> x,y [options]'"
                                .to_string(),
                        });
                    }
                    if args[0].eq_ignore_ascii_case("def") {
                        let name = args.get(1).copied().ok_or_else(|| Error::Dsl {
                            line: line_no,
                            message: "stamp def requires a stamp name".to_string(),
                        })?;
                        active_stamp_def = Some((name.to_string(), Vec::new(), line_no));
                    } else if args[0].eq_ignore_ascii_case("along") {
                        emit_stamp_along(
                            &args[1..],
                            state,
                            space,
                            line_no,
                            salt,
                            strokes,
                            directives,
                            bounds,
                            undo_steps,
                            redo_steps,
                            depth + 1,
                        )?;
                    } else {
                        emit_stamp_instance(
                            args,
                            state,
                            space,
                            line_no,
                            salt,
                            strokes,
                            directives,
                            bounds,
                            undo_steps,
                            redo_steps,
                            depth + 1,
                        )?;
                    }
                }
                "end" => {
                    return Err(Error::Dsl {
                        line: line_no,
                        message: "unexpected 'end' outside stamp def".to_string(),
                    });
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
                    *undo_steps = undo_steps.saturating_add(n.max(1));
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
                    *redo_steps = redo_steps.saturating_add(n.max(1));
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
                    emit_grid_strokes(&pts, smooth, &local, space, false, salt, strokes, bounds)?;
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
                    emit_grid_strokes(
                        &pts, false, &dot_state, space, false, salt, strokes, bounds,
                    )?;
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
                    emit_grid_strokes(
                        &arc_pts, false, &local, space, false, salt, strokes, bounds,
                    )?;
                }
                "grad" | "wash" => {
                    emit_gradient_fill(args, state, space, line_no, salt, strokes, bounds)?;
                }
                "oval" | "sfumato" => {
                    emit_oval_fill(args, state, space, line_no, salt, strokes, bounds)?;
                }
                "poly" | "fill" => {
                    emit_poly_fill(args, state, space, line_no, salt, strokes, bounds)?;
                }
                "glaze" | "air" => {
                    emit_glaze_stroke(args, state, space, line_no, salt, strokes, bounds)?;
                }
                "blob" | "shape" => {
                    emit_blob_fill(args, state, space, line_no, salt, strokes, bounds)?;
                }
                "hatch" | "shade" => {
                    emit_hatch_fill(args, state, space, line_no, salt, strokes, bounds)?;
                }
                "ribbon" | "band" => {
                    emit_ribbon_fill(args, state, space, line_no, salt, strokes, bounds)?;
                }
                "striate" | "flow" => {
                    emit_striate_strokes(args, state, space, line_no, salt, strokes, bounds)?;
                }
                "grain" | "woodblock" => {
                    emit_grain_texture(args, state, space, line_no, salt, strokes, bounds)?;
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

    if let Some((name, _, start_line)) = active_stamp_def {
        return Err(Error::Dsl {
            line: start_line,
            message: format!("unterminated stamp def '{name}' (missing 'end')"),
        });
    }
    if let Some((_, _, start_line)) = active_union_def {
        return Err(Error::Dsl {
            line: start_line,
            message: "unterminated union block (missing 'end')".to_string(),
        });
    }

    Ok(())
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
        } else if let Some(val) = tok
            .strip_prefix("tol=")
            .or_else(|| tok.strip_prefix("simplify="))
        {
            state.tolerance = parse_f32(val, line_no, "tol")?.clamp(0.0, 12.0);
        } else if let Some(val) = tok
            .strip_prefix("max_pts=")
            .or_else(|| tok.strip_prefix("budget="))
        {
            if val.eq_ignore_ascii_case("none") || val == "0" {
                state.max_points = None;
            } else {
                let cap = val.parse::<usize>().map_err(|_| Error::Dsl {
                    line: line_no,
                    message: format!("invalid max_pts '{val}'"),
                })?;
                state.max_points = Some(cap.max(2));
            }
        } else if let Some(val) = tok.strip_prefix("wp=") {
            state.width_profile = parse_profile_stops(val, line_no, "wp", 0.05, 2.5)?;
        } else if let Some(val) = tok.strip_prefix("pp=") {
            state.pressure_profile = parse_profile_stops(val, line_no, "pp", 0.05, 1.5)?;
        } else if tok.eq_ignore_ascii_case("flat") {
            state.flat = true;
        } else if let Some(val) = tok.strip_prefix("flat=") {
            state.flat = match val.to_ascii_lowercase().as_str() {
                "on" | "true" | "1" => true,
                "off" | "false" | "0" => false,
                _ => {
                    return Err(Error::Dsl {
                        line: line_no,
                        message: format!("invalid flat value '{val}' (expected on|off)"),
                    });
                }
            };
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

fn parse_clip_inset(val: &str, line_no: usize) -> Result<ClipInset> {
    if val.eq_ignore_ascii_case("auto") {
        Ok(ClipInset::Auto)
    } else {
        let v = parse_f32(val, line_no, "inset")?;
        if v < 0.0 || v > 200.0 {
            return Err(Error::Dsl {
                line: line_no,
                message: format!("clip inset '{val}' out of range (0..=200)"),
            });
        }
        Ok(ClipInset::Fixed(v))
    }
}

fn parse_profile_stops(
    val: &str,
    line_no: usize,
    field: &str,
    min_v: f32,
    max_v: f32,
) -> Result<Option<Vec<f32>>> {
    if val.eq_ignore_ascii_case("none") || val.eq_ignore_ascii_case("off") {
        return Ok(None);
    }
    let parts: Vec<f32> = val
        .split(':')
        .map(|p| Ok(parse_f32(p, line_no, field)?.clamp(min_v, max_v)))
        .collect::<Result<Vec<_>>>()?;
    if parts.len() < 2 || parts.len() > 8 {
        return Err(Error::Dsl {
            line: line_no,
            message: format!("{field} expects 2..=8 colon-separated stops (e.g. 0.25:1.0:0.15)"),
        });
    }
    Ok(Some(parts))
}

fn eval_profile(stops: &[f32], t: f32) -> f32 {
    if stops.len() < 2 {
        return stops.first().copied().unwrap_or(1.0);
    }
    let scaled = t.clamp(0.0, 1.0) * (stops.len() - 1) as f32;
    let idx = (scaled.floor() as usize).min(stops.len() - 2);
    let frac = scaled - idx as f32;
    stops[idx] + (stops[idx + 1] - stops[idx]) * frac
}

fn inset_clip_region(region: &ClipRegion, inset: f32) -> Option<ClipRegion> {
    if inset <= 0.01 {
        return Some(region.clone());
    }
    match region {
        ClipRegion::Rect(b) => {
            let min_x = b.min_x + inset;
            let max_x = b.max_x - inset;
            let min_y = b.min_y + inset;
            let max_y = b.max_y - inset;
            if max_x <= min_x || max_y <= min_y {
                None
            } else {
                Some(ClipRegion::Rect(GridBounds {
                    min_x,
                    min_y,
                    max_x,
                    max_y,
                }))
            }
        }
        ClipRegion::Poly(verts) => {
            if verts.len() < 3 {
                return None;
            }
            // Signed area determines winding so edge normals always point inward.
            let mut area2 = 0.0_f32;
            for i in 0..verts.len() {
                let a = verts[i];
                let b = verts[(i + 1) % verts.len()];
                area2 += a.0 * b.1 - b.0 * a.1;
            }
            let sign = if area2 >= 0.0 { 1.0_f32 } else { -1.0_f32 };
            let mut out = Vec::with_capacity(verts.len());
            for i in 0..verts.len() {
                let prev = verts[(i + verts.len() - 1) % verts.len()];
                let curr = verts[i];
                let next = verts[(i + 1) % verts.len()];
                let e1 = (curr.0 - prev.0, curr.1 - prev.1);
                let e2 = (next.0 - curr.0, next.1 - curr.1);
                let l1 = e1.0.hypot(e1.1).max(1e-5);
                let l2 = e2.0.hypot(e2.1).max(1e-5);
                let n1 = (-e1.1 / l1 * sign, e1.0 / l1 * sign);
                let n2 = (-e2.1 / l2 * sign, e2.0 / l2 * sign);
                let bx = n1.0 + n2.0;
                let by = n1.1 + n2.1;
                let bl = bx.hypot(by);
                if bl > 1e-4 {
                    let dot = (n1.0 * (bx / bl) + n1.1 * (by / bl)).max(0.35);
                    let dist = (inset / dot).min(inset * 2.5);
                    out.push((curr.0 + (bx / bl) * dist, curr.1 + (by / bl) * dist));
                } else {
                    out.push((curr.0 + n1.0 * inset, curr.1 + n1.1 * inset));
                }
            }
            Some(ClipRegion::Poly(out))
        }
    }
}

fn parse_clip_shape(args: &[&str], line_no: usize) -> Result<ClipRegion> {
    let kind = args[0].to_ascii_lowercase();
    let rest = &args[1..];
    match kind.as_str() {
        "rect" => {
            let mut pts = Vec::new();
            for &tok in rest {
                pts.push(try_parse_point(tok).ok_or_else(|| Error::Dsl {
                    line: line_no,
                    message: format!("invalid clip cut rect point '{tok}'"),
                })?);
            }
            if pts.len() < 2 {
                return Err(Error::Dsl {
                    line: line_no,
                    message: "clip cut rect requires x1,y1 x2,y2".to_string(),
                });
            }
            Ok(ClipRegion::Rect(GridBounds {
                min_x: pts[0].0.min(pts[1].0),
                min_y: pts[0].1.min(pts[1].1),
                max_x: pts[0].0.max(pts[1].0),
                max_y: pts[0].1.max(pts[1].1),
            }))
        }
        "poly" => {
            let mut verts = Vec::new();
            for &tok in rest {
                verts.push(try_parse_point(tok).ok_or_else(|| Error::Dsl {
                    line: line_no,
                    message: format!("invalid clip cut poly point '{tok}'"),
                })?);
            }
            if verts.len() < 3 {
                return Err(Error::Dsl {
                    line: line_no,
                    message: "clip cut poly requires at least 3 x,y vertices".to_string(),
                });
            }
            Ok(ClipRegion::Poly(verts))
        }
        "spline" | "blob" => {
            let mut verts = Vec::new();
            for &tok in rest {
                verts.push(try_parse_point(tok).ok_or_else(|| Error::Dsl {
                    line: line_no,
                    message: format!("invalid clip cut spline point '{tok}'"),
                })?);
            }
            if verts.len() < 3 {
                return Err(Error::Dsl {
                    line: line_no,
                    message: "clip cut spline requires at least 3 x,y points".to_string(),
                });
            }
            let v2: Vec<Vec2> = verts.iter().map(|&(x, y)| Vec2::new(x, y)).collect();
            let smooth = sample_catmull_rom(&v2, true, 0.5, 4.0)?
                .into_iter()
                .map(|p| (p.x, p.y))
                .collect();
            Ok(ClipRegion::Poly(smooth))
        }
        "oval" => {
            let mut pts = Vec::new();
            let mut rot_deg = 0.0_f32;
            for &tok in rest {
                if let Some(val) = tok.strip_prefix("rot=").or_else(|| tok.strip_prefix("a=")) {
                    rot_deg = parse_f32(val, line_no, "rot")?;
                } else {
                    pts.push(try_parse_point(tok).ok_or_else(|| Error::Dsl {
                        line: line_no,
                        message: format!("invalid clip cut oval token '{tok}'"),
                    })?);
                }
            }
            if pts.len() < 2 {
                return Err(Error::Dsl {
                    line: line_no,
                    message: "clip cut oval requires cx,cy rx,ry".to_string(),
                });
            }
            Ok(ClipRegion::Poly(sample_oval_polygon(
                pts[0],
                pts[1].0.abs(),
                pts[1].1.abs(),
                rot_deg,
                32,
            )))
        }
        other => Err(Error::Dsl {
            line: line_no,
            message: format!("unknown clip cut shape '{other}' (expected rect|poly|spline|oval)"),
        }),
    }
}

fn sample_oval_polygon(
    center: (f32, f32),
    rx: f32,
    ry: f32,
    rot_deg: f32,
    steps: usize,
) -> Vec<(f32, f32)> {
    let rad = rot_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    let mut out = Vec::with_capacity(steps);
    for i in 0..steps {
        let a = (i as f32 / steps as f32) * 2.0 * PI;
        let lx = a.cos() * rx;
        let ly = a.sin() * ry;
        out.push((
            center.0 + lx * cos_a - ly * sin_a,
            center.1 + lx * sin_a + ly * cos_a,
        ));
    }
    out
}

fn subtract_clip_region(polylines: Vec<Vec<(f32, f32)>>, cut: &ClipRegion) -> Vec<Vec<(f32, f32)>> {
    let poly_owned: Vec<(f32, f32)> = match cut {
        ClipRegion::Rect(b) => vec![
            (b.min_x, b.min_y),
            (b.max_x, b.min_y),
            (b.max_x, b.max_y),
            (b.min_x, b.max_y),
        ],
        ClipRegion::Poly(v) => v.clone(),
    };
    if poly_owned.len() < 3 {
        return polylines;
    }
    let poly_v: Vec<Vec2> = poly_owned.iter().map(|&(x, y)| Vec2::new(x, y)).collect();
    let mut result = Vec::new();

    for pts in polylines {
        let mut current: Vec<(f32, f32)> = Vec::new();
        for win in pts.windows(2) {
            let (a, b) = (win[0], win[1]);
            let dx = b.0 - a.0;
            let dy = b.1 - a.1;
            let mut ts = vec![0.0_f32, 1.0_f32];
            for i in 0..poly_owned.len() {
                let c = poly_owned[i];
                let d = poly_owned[(i + 1) % poly_owned.len()];
                let ex = d.0 - c.0;
                let ey = d.1 - c.1;
                let denom = dx * ey - dy * ex;
                if denom.abs() < 1e-7 {
                    continue;
                }
                let acx = c.0 - a.0;
                let acy = c.1 - a.1;
                let t = (acx * ey - acy * ex) / denom;
                let u = (acx * dy - acy * dx) / denom;
                if (0.0..=1.0).contains(&t) && (-1e-5..=1.0 + 1e-5).contains(&u) {
                    ts.push(t);
                }
            }
            ts.sort_by(f32::total_cmp);
            ts.dedup_by(|x, y| (*x - *y).abs() < 1e-5);

            let mut kept_any = false;
            for pair in ts.windows(2) {
                let (t0, t1) = (pair[0], pair[1]);
                if t1 - t0 < 1e-5 {
                    continue;
                }
                let tm = 0.5 * (t0 + t1);
                let mid = Vec2::new(a.0 + dx * tm, a.1 + dy * tm);
                if !point_in_polygon(mid, &poly_v) {
                    kept_any = true;
                    let p0 = (a.0 + dx * t0, a.1 + dy * t0);
                    let p1 = (a.0 + dx * t1, a.1 + dy * t1);
                    let cont = current
                        .last()
                        .is_some_and(|&(lx, ly)| (lx - p0.0).hypot(ly - p0.1) < 0.25);
                    if cont {
                        current.push(p1);
                    } else {
                        if current.len() >= 2 {
                            result.push(std::mem::take(&mut current));
                        }
                        current = vec![p0, p1];
                    }
                }
            }
            if !kept_any {
                if current.len() >= 2 {
                    result.push(std::mem::take(&mut current));
                } else {
                    current.clear();
                }
            }
        }
        if current.len() >= 2 {
            result.push(current);
        }
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn emit_grid_strokes(
    grid_pts: &[(f32, f32)],
    smooth: bool,
    state: &BrushState,
    space: GridSpace,
    constant_pressure: bool,
    salt: &mut u64,
    out: &mut Vec<LayeredStroke>,
    bounds: &mut Option<GridBounds>,
) -> Result<()> {
    if grid_pts.len() < 2 {
        return Ok(());
    }
    let dense: Vec<(f32, f32)> = if smooth && grid_pts.len() >= 3 {
        let vec2s: Vec<Vec2> = grid_pts.iter().map(|&(x, y)| Vec2::new(x, y)).collect();
        sample_catmull_rom(&vec2s, false, 0.5, 6.0)?
            .into_iter()
            .map(|v| (v.x, v.y))
            .collect()
    } else {
        grid_pts.to_vec()
    };

    let mut segments = match state.clip.as_ref() {
        Some(region) => {
            let inset_grid = match state.clip_inset {
                ClipInset::Auto => 0.5 * state.width * (0.62 + 0.38 * state.pressure),
                ClipInset::Fixed(v) => v.max(0.0),
            };
            let Some(effective) = inset_clip_region(region, inset_grid) else {
                return Ok(());
            };
            clip_polyline(&dense, &effective)
        }
        None => vec![dense],
    };

    for cut in &state.clip_cuts {
        if segments.is_empty() {
            break;
        }
        segments = subtract_clip_region(segments, cut);
    }

    for seg in segments {
        if seg.len() < 2 {
            continue;
        }
        let built =
            synthesize_grid_stroke(&seg, false, state, space, constant_pressure, salt, bounds)?;
        out.push(LayeredStroke {
            layer: state.layer.clone(),
            stroke: built,
        });
    }
    Ok(())
}

fn clip_polyline(pts: &[(f32, f32)], region: &ClipRegion) -> Vec<Vec<(f32, f32)>> {
    let mut result: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut current: Vec<(f32, f32)> = Vec::new();

    for win in pts.windows(2) {
        let (a, b) = (win[0], win[1]);
        let clipped_pieces = match region {
            ClipRegion::Rect(rect) => clip_segment_rect(a, b, *rect).into_iter().collect(),
            ClipRegion::Poly(poly) => clip_segment_poly(a, b, poly),
        };
        if clipped_pieces.is_empty() {
            if current.len() >= 2 {
                result.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
            continue;
        }
        for (p0, p1) in clipped_pieces {
            let cont = current
                .last()
                .is_some_and(|&(lx, ly)| (lx - p0.0).hypot(ly - p0.1) < 0.25);
            if cont {
                current.push(p1);
            } else {
                if current.len() >= 2 {
                    result.push(std::mem::take(&mut current));
                }
                current = vec![p0, p1];
            }
        }
    }
    if current.len() >= 2 {
        result.push(current);
    }
    result
}

/// Liang-Barsky parametric segment clipping against an axis-aligned rectangle.
fn clip_segment_rect(
    a: (f32, f32),
    b: (f32, f32),
    rect: GridBounds,
) -> Option<((f32, f32), (f32, f32))> {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let mut t0 = 0.0_f32;
    let mut t1 = 1.0_f32;

    let checks = [
        (-dx, a.0 - rect.min_x),
        (dx, rect.max_x - a.0),
        (-dy, a.1 - rect.min_y),
        (dy, rect.max_y - a.1),
    ];
    for (p, q) in checks {
        if p.abs() < 1e-7 {
            if q < 0.0 {
                return None;
            }
        } else {
            let t = q / p;
            if p < 0.0 {
                if t > t1 {
                    return None;
                }
                t0 = t0.max(t);
            } else {
                if t < t0 {
                    return None;
                }
                t1 = t1.min(t);
            }
        }
    }
    if t1 < t0 {
        return None;
    }
    Some((
        (a.0 + dx * t0, a.1 + dy * t0),
        (a.0 + dx * t1, a.1 + dy * t1),
    ))
}

/// Exact segment clipping against an arbitrary closed polygon (convex or concave).
fn clip_segment_poly(
    a: (f32, f32),
    b: (f32, f32),
    poly: &[(f32, f32)],
) -> Vec<((f32, f32), (f32, f32))> {
    if poly.len() < 3 {
        return Vec::new();
    }
    let poly_v: Vec<Vec2> = poly.iter().map(|&(x, y)| Vec2::new(x, y)).collect();
    let mut ts = vec![0.0_f32, 1.0_f32];
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;

    for i in 0..poly.len() {
        let c = poly[i];
        let d = poly[(i + 1) % poly.len()];
        let ex = d.0 - c.0;
        let ey = d.1 - c.1;
        let denom = dx * ey - dy * ex;
        if denom.abs() < 1e-7 {
            continue;
        }
        let acx = c.0 - a.0;
        let acy = c.1 - a.1;
        let t = (acx * ey - acy * ex) / denom;
        let u = (acx * dy - acy * dx) / denom;
        if (0.0..=1.0).contains(&t) && (-1e-5..=1.0 + 1e-5).contains(&u) {
            ts.push(t);
        }
    }
    ts.sort_by(f32::total_cmp);
    ts.dedup_by(|x, y| (*x - *y).abs() < 1e-5);

    let mut out = Vec::new();
    for pair in ts.windows(2) {
        let (t0, t1) = (pair[0], pair[1]);
        if t1 - t0 < 1e-5 {
            continue;
        }
        let tm = 0.5 * (t0 + t1);
        let mid = Vec2::new(a.0 + dx * tm, a.1 + dy * tm);
        if point_in_polygon(mid, &poly_v) {
            out.push((
                (a.0 + dx * t0, a.1 + dy * t0),
                (a.0 + dx * t1, a.1 + dy * t1),
            ));
        }
    }
    out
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

    let mut poly = if smooth && native_pts.len() >= 3 {
        sample_catmull_rom(&native_pts, false, 0.5, 8.0)?
    } else {
        native_pts
    };

    let width_native = space.width_to_native(state.width);
    let total_len = polyline_length(&poly);
    let is_miniature = total_len < 4.5;

    // Guarantee reliable miniature stroke geometry (short 2-point calligraphy/detail marks never vanish).
    if is_miniature {
        let first = poly[0];
        let last = *poly.last().unwrap_or(&first);
        let dx = last.x - first.x;
        let dy = last.y - first.y;
        let dist = dx.hypot(dy);
        let (ux, uy) = if dist > 1e-4 {
            (dx / dist, dy / dist)
        } else {
            (1.0, 0.0)
        };
        let half = (width_native * 0.35).clamp(1.6, 4.5).max(dist * 0.5);
        let mid = Vec2::new(0.5 * (first.x + last.x), 0.5 * (first.y + last.y));
        poly = vec![
            space
                .canvas
                .clamp(Vec2::new(mid.x - ux * half, mid.y - uy * half)),
            space.canvas.clamp(mid),
            space
                .canvas
                .clamp(Vec2::new(mid.x + ux * half, mid.y + uy * half)),
        ];
    }

    // Adaptive point spacing: coarser on straight/constant fills, fine on miniature & curved strokes.
    let spacing = if is_miniature {
        (polyline_length(&poly) / 3.0).clamp(0.8, 2.5)
    } else if constant_pressure {
        (width_native * 1.15).clamp(8.0, 36.0)
    } else {
        (width_native * 0.48).clamp(2.4, 16.0)
    };

    let is_flat = state.flat;
    let pressure = if constant_pressure || is_miniature || is_flat {
        DynamicsCurve::constant(state.pressure)
    } else {
        DynamicsCurve::bell((state.pressure * 0.45).max(0.22), state.pressure, 0.5)
    };
    let taper = if is_flat {
        TaperEnvelope {
            start_fraction: 0.0,
            end_fraction: 0.0,
            min_scale: 1.0,
            power: 1.0,
        }
    } else if constant_pressure {
        TaperEnvelope {
            start_fraction: 0.04,
            end_fraction: 0.04,
            min_scale: state.taper.max(0.92),
            power: 1.0,
        }
    } else if is_miniature {
        TaperEnvelope {
            start_fraction: 0.10,
            end_fraction: 0.10,
            min_scale: state.taper.max(0.75),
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
        position: if is_miniature || is_flat {
            0.0
        } else {
            (width_native * 0.025).min(1.2)
        },
        width: if is_miniature || is_flat { 0.0 } else { 0.04 },
        pressure: if is_miniature || is_flat { 0.0 } else { 0.03 },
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

    let mut stroke = config.synthesize_polyline(space.profile, &poly, next_salt(salt))?;

    // Apply optional longitudinal width/pressure profiles before simplification so dynamics are preserved.
    if !is_miniature && (state.width_profile.is_some() || state.pressure_profile.is_some()) {
        let n = stroke.line.points.len();
        if n >= 2 {
            let mut cum = Vec::with_capacity(n);
            cum.push(0.0_f32);
            for w in stroke.line.points.windows(2) {
                let d = (w[1].x - w[0].x).hypot(w[1].y - w[0].y);
                cum.push(cum.last().copied().unwrap_or(0.0) + d);
            }
            let total = cum.last().copied().unwrap_or(1.0).max(1e-4);
            for (i, pt) in stroke.line.points.iter_mut().enumerate() {
                let u = cum[i] / total;
                if let Some(wp) = state.width_profile.as_deref() {
                    let scale = eval_profile(wp, u);
                    pt.width = quantize_width((width_native * scale).clamp(0.6, 120.0));
                }
                if let Some(pp) = state.pressure_profile.as_deref() {
                    let scale = eval_profile(pp, u);
                    pt.pressure = quantize_pressure((state.pressure * scale).clamp(0.05, 1.0));
                }
            }
        }
    }

    // Curvature-preserving point simplification slashes redundant points on straight sweeps/hatches
    // while preserving high-curvature curl vertices via stronger curvature weighting.
    if !is_miniature && state.tolerance > 0.0 && stroke.line.points.len() > 6 {
        let tol_native =
            state.tolerance * space.native_per_grid * if constant_pressure { 1.4 } else { 0.75 };
        let curv_weight = if constant_pressure { 2.5 } else { 4.5 };
        stroke = simplify_synthesized_stroke(&stroke, tol_native, curv_weight, 3)?;
    }

    if let Some(cap) = state.max_points
        && stroke.line.points.len() > cap
    {
        stroke = decimate_synthesized_stroke(&stroke, cap);
    }

    Ok(stroke)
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
        emit_grid_strokes(
            &row_pts,
            true,
            &stroke_state,
            space,
            true,
            salt,
            out,
            bounds,
        )?;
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
            emit_grid_strokes(
                &row_pts,
                true,
                &stroke_state,
                space,
                true,
                salt,
                out,
                bounds,
            )?;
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
    emit_grid_strokes(&rim_pts, false, &rim_state, space, true, salt, out, bounds)?;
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
            emit_grid_strokes(
                &row_pts,
                true,
                &stroke_state,
                space,
                true,
                salt,
                out,
                bounds,
            )?;
        }
    }

    // Soft perimeter stroke so polygon silhouettes stay crisp and cohesive.
    let mut closed = verts;
    closed.push(closed[0]);
    let mut rim = local.clone();
    rim.color = mix_color(c1, c2, 0.5, 0.0);
    rim.width = (brush_w * 0.72).max(2.5);
    emit_grid_strokes(&closed, false, &rim, space, true, salt, out, bounds)?;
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
        emit_grid_strokes(&pts, true, &pass_state, space, false, salt, out, bounds)?;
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
            emit_grid_strokes(
                &row_pts,
                true,
                &stroke_state,
                space,
                true,
                salt,
                out,
                bounds,
            )?;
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
        emit_grid_strokes(&closed, false, &ink_state, space, true, salt, out, bounds)?;
    } else {
        let mut rim = local.clone();
        rim.color = mix_color(c1, c2, 0.5, 0.0);
        rim.width = (brush_w * 0.68).max(2.5);
        emit_grid_strokes(&closed, false, &rim, space, true, salt, out, bounds)?;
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
                emit_grid_strokes(&pts, true, &local, space, false, salt, out, bounds)?;
            }
        }
    }
    Ok(())
}

type GridCurve = Vec<(f32, f32)>;
type CurveLut = (GridCurve, Vec<f32>, f32);

/// Samples a Catmull-Rom guide pair with recursive local chord-error subdivision (no coarse global
/// cap) so tight curls subdivide densely while gentle spans stay compact.
fn adaptive_guide_samples(
    ctrl_a: &[(f32, f32)],
    ctrl_b: &[(f32, f32)],
    max_err: f32,
) -> Result<(GridCurve, GridCurve)> {
    let err = max_err.clamp(0.05, 8.0);
    let build_lut = |ctrl: &[(f32, f32)]| -> Result<CurveLut> {
        let dense: Vec<(f32, f32)> = if ctrl.len() >= 3 {
            let v: Vec<Vec2> = ctrl.iter().map(|&(x, y)| Vec2::new(x, y)).collect();
            sample_catmull_rom(&v, false, 0.5, 1.5)?
                .into_iter()
                .map(|p| (p.x, p.y))
                .collect()
        } else {
            ctrl.to_vec()
        };
        let mut cum = Vec::with_capacity(dense.len());
        cum.push(0.0_f32);
        for w in dense.windows(2) {
            cum.push(cum.last().copied().unwrap_or(0.0) + (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1));
        }
        let total = cum.last().copied().unwrap_or(0.0).max(1e-4);
        Ok((dense, cum, total))
    };

    let (da, ca, ta) = build_lut(ctrl_a)?;
    let (db, cb, tb) = build_lut(ctrl_b)?;

    let eval_lut = |pts: &[(f32, f32)], cum: &[f32], total: f32, u: f32| -> (f32, f32) {
        let target = total * u.clamp(0.0, 1.0);
        let idx = cum
            .partition_point(|&d| d < target)
            .saturating_sub(1)
            .min(pts.len().saturating_sub(2));
        let d0 = cum[idx];
        let d1 = cum[idx + 1];
        let frac = if (d1 - d0).abs() > 1e-6 {
            ((target - d0) / (d1 - d0)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let p0 = pts[idx];
        let p1 = pts[idx + 1];
        (p0.0 + (p1.0 - p0.0) * frac, p0.1 + (p1.1 - p0.1) * frac)
    };

    let chord_err = |p0: (f32, f32), pm: (f32, f32), p1: (f32, f32)| -> f32 {
        let dx = p1.0 - p0.0;
        let dy = p1.1 - p0.1;
        let len = dx.hypot(dy);
        if len < 1e-5 {
            (pm.0 - p0.0).hypot(pm.1 - p0.1)
        } else {
            ((pm.0 - p0.0) * dy - (pm.1 - p0.1) * dx).abs() / len
        }
    };

    let mut params: Vec<f32> = Vec::with_capacity(64);
    params.push(0.0);
    // Start with 16 coarse spans and recursively subdivide locally wherever chord error exceeds `err`.
    let init_spans = 16usize;
    let mut stack: Vec<(f32, f32, usize)> = Vec::new();
    for i in (0..init_spans).rev() {
        stack.push((
            i as f32 / init_spans as f32,
            (i + 1) as f32 / init_spans as f32,
            0,
        ));
    }

    while let Some((u0, u1, depth)) = stack.pop() {
        let um = 0.5 * (u0 + u1);
        let a0 = eval_lut(&da, &ca, ta, u0);
        let am = eval_lut(&da, &ca, ta, um);
        let a1 = eval_lut(&da, &ca, ta, u1);
        let b0 = eval_lut(&db, &cb, tb, u0);
        let bm = eval_lut(&db, &cb, tb, um);
        let b1 = eval_lut(&db, &cb, tb, u1);

        let e_a = chord_err(a0, am, a1);
        let e_b = chord_err(b0, bm, b1);
        let span_len = (a1.0 - a0.0)
            .hypot(a1.1 - a0.1)
            .max((b1.0 - b0.0).hypot(b1.1 - b0.1));
        if (e_a > err || e_b > err || span_len > 48.0)
            && depth < 6
            && params.len() + stack.len() < 512
        {
            stack.push((um, u1, depth + 1));
            stack.push((u0, um, depth + 1));
        } else {
            params.push(u1);
        }
    }

    let ga: Vec<(f32, f32)> = params.iter().map(|&u| eval_lut(&da, &ca, ta, u)).collect();
    let gb: Vec<(f32, f32)> = params.iter().map(|&u| eval_lut(&db, &cb, tb, u)).collect();
    Ok((ga, gb))
}

/// Samples a guide spline uniformly into `count` arc-length-parameterized grid points.
fn sample_guide_uniform(ctrl: &[(f32, f32)], count: usize) -> Result<Vec<(f32, f32)>> {
    let dense: Vec<(f32, f32)> = if ctrl.len() >= 3 {
        let vec2s: Vec<Vec2> = ctrl.iter().map(|&(x, y)| Vec2::new(x, y)).collect();
        sample_catmull_rom(&vec2s, false, 0.5, 2.5)?
            .into_iter()
            .map(|v| (v.x, v.y))
            .collect()
    } else {
        ctrl.to_vec()
    };

    let mut cum = Vec::with_capacity(dense.len());
    cum.push(0.0_f32);
    for w in dense.windows(2) {
        let seg = (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1);
        cum.push(cum.last().copied().unwrap_or(0.0) + seg);
    }
    let total = cum.last().copied().unwrap_or(0.0).max(1e-4);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let target = total * (i as f32 / (count - 1).max(1) as f32);
        let idx = cum
            .partition_point(|&d| d < target)
            .saturating_sub(1)
            .min(dense.len().saturating_sub(2));
        let d0 = cum[idx];
        let d1 = cum[idx + 1];
        let frac = if (d1 - d0).abs() > 1e-6 {
            ((target - d0) / (d1 - d0)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let a = dense[idx];
        let b = dense[idx + 1];
        out.push((a.0 + (b.0 - a.0) * frac, a.1 + (b.1 - a.1) * frac));
    }
    Ok(out)
}

/// Smooth variable-width tapered ribbon fill between two Catmull-Rom guide splines
/// (`ribbon [overrides] x1,y1 ... | x1',y1' ... [#c2] [rows=<n>] [err=<n>] [outline=#hex] [ow=<n>]`).
fn emit_ribbon_fill(
    args: &[&str],
    base_state: &BrushState,
    space: GridSpace,
    line_no: usize,
    salt: &mut u64,
    out: &mut Vec<LayeredStroke>,
    bounds: &mut Option<GridBounds>,
) -> Result<()> {
    let mut local = base_state.clone();
    let mut side_a = Vec::new();
    let mut side_b = Vec::new();
    let mut colors = Vec::new();
    let mut explicit_rows: Option<usize> = None;
    let mut max_err = 0.35_f32;
    let mut outline_color: Option<InkColor> = None;
    let mut outline_width: Option<f32> = None;
    let mut in_b = false;

    for &tok in args {
        if tok == "|" {
            in_b = true;
        } else if let Some(val) = tok.strip_prefix("rows=") {
            explicit_rows = Some(val.parse::<usize>().map_err(|_| Error::Dsl {
                line: line_no,
                message: format!("invalid rows '{val}'"),
            })?);
        } else if let Some(val) = tok.strip_prefix("err=") {
            max_err = parse_f32(val, line_no, "err")?.clamp(0.05, 8.0);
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
            if in_b {
                side_b.push(p);
            } else {
                side_a.push(p);
            }
        } else if tok.starts_with('#') {
            colors.push(parse_hex_color(tok, line_no)?);
        } else {
            apply_brush_tokens(&[tok], &mut local, line_no)?;
        }
    }

    if !in_b || side_a.len() < 2 || side_b.len() < 2 {
        return Err(Error::Dsl {
            line: line_no,
            message: "ribbon requires two splines separated by '|' (at least 2 points each)"
                .to_string(),
        });
    }

    let (ga, gb) = adaptive_guide_samples(&side_a, &side_b, max_err)?;
    let max_sep = ga
        .iter()
        .zip(&gb)
        .map(|(a, b)| (b.0 - a.0).hypot(b.1 - a.1))
        .fold(1.0_f32, f32::max);

    let brush_w = local.width.max(3.0);
    let rows = explicit_rows
        .unwrap_or_else(|| ((max_sep / (brush_w * 0.48)).ceil() as usize + 1).clamp(2, 80))
        .clamp(2, 140);
    let c1 = colors
        .first()
        .copied()
        .map(color_to_rgb)
        .unwrap_or_else(|| color_to_rgb(local.color));
    let c2 = colors.get(1).copied().map(color_to_rgb).unwrap_or(c1);
    let mut rng = SeededRng::new(next_salt(salt));

    for i in 0..rows {
        let v = i as f32 / (rows - 1) as f32;
        let pts: Vec<(f32, f32)> = ga
            .iter()
            .zip(&gb)
            .map(|(a, b)| (a.0 + (b.0 - a.0) * v, a.1 + (b.1 - a.1) * v))
            .collect();
        let mut st = local.clone();
        st.color = mix_color(c1, c2, v, (rng.next_f32() - 0.5) * 4.0);
        st.width = (max_sep / rows as f32 * 1.55).clamp(brush_w * 0.75, brush_w * 1.35);
        emit_grid_strokes(&pts, false, &st, space, true, salt, out, bounds)?;
    }

    if let Some(oc) = outline_color {
        let mut ink = local.clone();
        ink.tool = BrushTool::Calligraphy;
        ink.color = oc;
        ink.width = outline_width.unwrap_or(4.0);
        ink.pressure = 0.94;
        ink.taper = 0.72;
        emit_grid_strokes(&ga, false, &ink, space, true, salt, out, bounds)?;
        emit_grid_strokes(&gb, false, &ink, space, true, salt, out, bounds)?;
    }
    Ok(())
}

/// Parallel curved flow / striation strokes interpolated between two Catmull-Rom guide splines
/// (`striate [overrides] x1,y1 ... | x1',y1' ... [#c2] [count=<n>] [spacing=<n>] [err=<n>] [w0=<n>] [w1=<n>]`).
fn emit_striate_strokes(
    args: &[&str],
    base_state: &BrushState,
    space: GridSpace,
    line_no: usize,
    salt: &mut u64,
    out: &mut Vec<LayeredStroke>,
    bounds: &mut Option<GridBounds>,
) -> Result<()> {
    let mut local = base_state.clone();
    let mut side_a = Vec::new();
    let mut side_b = Vec::new();
    let mut colors = Vec::new();
    let mut explicit_count: Option<usize> = None;
    let mut spacing: Option<f32> = None;
    let mut max_err = 0.35_f32;
    let mut w0: Option<f32> = None;
    let mut w1: Option<f32> = None;
    let mut in_b = false;

    for &tok in args {
        if tok == "|" {
            in_b = true;
        } else if let Some(val) = tok
            .strip_prefix("count=")
            .or_else(|| tok.strip_prefix("n="))
        {
            explicit_count = Some(val.parse::<usize>().map_err(|_| Error::Dsl {
                line: line_no,
                message: format!("invalid count '{val}'"),
            })?);
        } else if let Some(val) = tok
            .strip_prefix("spacing=")
            .or_else(|| tok.strip_prefix("sp="))
        {
            spacing = Some(parse_f32(val, line_no, "spacing")?.clamp(1.5, 120.0));
        } else if let Some(val) = tok.strip_prefix("err=") {
            max_err = parse_f32(val, line_no, "err")?.clamp(0.05, 8.0);
        } else if let Some(val) = tok.strip_prefix("w0=") {
            w0 = Some(parse_f32(val, line_no, "w0")?.clamp(0.5, 120.0));
        } else if let Some(val) = tok.strip_prefix("w1=") {
            w1 = Some(parse_f32(val, line_no, "w1")?.clamp(0.5, 120.0));
        } else if let Some(p) = try_parse_point(tok) {
            if in_b {
                side_b.push(p);
            } else {
                side_a.push(p);
            }
        } else if tok.starts_with('#') {
            colors.push(parse_hex_color(tok, line_no)?);
        } else {
            apply_brush_tokens(&[tok], &mut local, line_no)?;
        }
    }

    if !in_b || side_a.len() < 2 || side_b.len() < 2 {
        return Err(Error::Dsl {
            line: line_no,
            message: "striate requires two splines separated by '|' (at least 2 points each)"
                .to_string(),
        });
    }

    let (ga, gb) = adaptive_guide_samples(&side_a, &side_b, max_err)?;
    let samples = ga.len().max(1);
    let mean_sep = ga
        .iter()
        .zip(&gb)
        .map(|(a, b)| (b.0 - a.0).hypot(b.1 - a.1))
        .sum::<f32>()
        / samples as f32;

    let count = explicit_count
        .unwrap_or_else(|| {
            if let Some(sp) = spacing {
                ((mean_sep / sp).round() as usize).clamp(2, 96)
            } else {
                ((mean_sep / (local.width * 1.9).max(5.0)).round() as usize).clamp(3, 64)
            }
        })
        .clamp(2, 120);

    let c1 = colors
        .first()
        .copied()
        .map(color_to_rgb)
        .unwrap_or_else(|| color_to_rgb(local.color));
    let c2 = colors.get(1).copied().map(color_to_rgb).unwrap_or(c1);
    let width_start = w0.unwrap_or(local.width);
    let width_end = w1.unwrap_or(width_start);
    let mut rng = SeededRng::new(next_salt(salt));

    for i in 0..count {
        let v = (i as f32 + 0.5) / count as f32;
        let pts: Vec<(f32, f32)> = ga
            .iter()
            .zip(&gb)
            .map(|(a, b)| {
                let jx = (rng.next_f32() - 0.5) * 0.4;
                let jy = (rng.next_f32() - 0.5) * 0.4;
                (a.0 + (b.0 - a.0) * v + jx, a.1 + (b.1 - a.1) * v + jy)
            })
            .collect();
        let mut st = local.clone();
        st.color = mix_color(c1, c2, v, (rng.next_f32() - 0.5) * 4.0);
        st.width = width_start + (width_end - width_start) * v;
        emit_grid_strokes(&pts, false, &st, space, false, salt, out, bounds)?;
    }
    Ok(())
}

/// Evaluates a smooth coherent low-frequency 2D displacement field keyed strictly by local
/// stamp coordinates `(lx, ly)` and `seed`, preserving exact registration between matching
/// fill and outline vertices while varying silhouettes organically.
fn coherent_warp(lx: f32, ly: f32, seed: u64, amp: f32) -> (f32, f32) {
    if amp <= 0.0 {
        return (0.0, 0.0);
    }
    let mut rng = SeededRng::new(seed ^ 0x517C_C1B7_2722_0A95);
    let p1 = rng.next_f32() * 2.0 * PI;
    let p2 = rng.next_f32() * 2.0 * PI;
    let p3 = rng.next_f32() * 2.0 * PI;
    let p4 = rng.next_f32() * 2.0 * PI;
    let dx = (0.65 * (lx * 0.055 + ly * 0.032 + p1).sin()
        + 0.35 * (lx * 0.095 - ly * 0.072 + p2).cos())
        * amp;
    let dy = (0.65 * (lx * 0.036 - ly * 0.058 + p3).cos()
        + 0.35 * (lx * 0.078 + ly * 0.092 + p4).sin())
        * amp;
    (dx, dy)
}

#[allow(clippy::too_many_arguments)]
fn expand_and_emit_stamp(
    body: &[String],
    mut local: BrushState,
    tx: f32,
    ty: f32,
    sx: f32,
    sy: f32,
    rot_deg: f32,
    flip_x: bool,
    flip_y: bool,
    warp: f32,
    seed: u64,
    space: GridSpace,
    salt: &mut u64,
    strokes: &mut Vec<LayeredStroke>,
    directives: &mut Vec<LayerDirective>,
    bounds: &mut Option<GridBounds>,
    undo_steps: &mut usize,
    redo_steps: &mut usize,
    depth: usize,
) -> Result<()> {
    let fx = if flip_x { -sx } else { sx };
    let fy = if flip_y { -sy } else { sy };
    let avg_scale = 0.5 * (sx.abs() + sy.abs());
    let rad = rot_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());

    let mut expanded_lines = Vec::with_capacity(body.len());
    for stmt in body {
        let mut out_tokens = Vec::new();
        for tok in stmt.split_whitespace() {
            if let Some((lx, ly)) = try_parse_point(tok) {
                let (wx, wy) = coherent_warp(lx, ly, seed, warp);
                let px = (lx + wx) * fx;
                let py = (ly + wy) * fy;
                let rx = px * cos_a - py * sin_a;
                let ry = px * sin_a + py * cos_a;
                out_tokens.push(format!("{:.2},{:.2}", tx + rx, ty + ry));
            } else if let Some(val) = tok.strip_prefix("w=")
                && let Ok(w) = val.parse::<f32>()
            {
                out_tokens.push(format!("w={:.2}", (w * avg_scale).clamp(0.5, 300.0)));
            } else if let Some(val) = tok.strip_prefix("ow=")
                && let Ok(ow) = val.parse::<f32>()
            {
                out_tokens.push(format!("ow={:.2}", (ow * avg_scale).clamp(0.8, 40.0)));
            } else if let Some(val) = tok.strip_prefix("r=")
                && let Ok(r) = val.parse::<f32>()
            {
                out_tokens.push(format!("r={:.2}", (r * avg_scale).max(0.4)));
            } else {
                out_tokens.push(tok.to_string());
            }
        }
        expanded_lines.push(out_tokens.join(" "));
    }

    let expanded = expanded_lines.join("\n");
    compile_dsl_inner(
        &expanded, space, &mut local, salt, strokes, directives, bounds, undo_steps, redo_steps,
        depth,
    )
}

/// Distributes weighted compound stamps along a Catmull-Rom guide spline with tangent alignment
/// (`stamp along <name[:w],...> x1,y1 x2,y2 ... [count=<n>] [spacing=<n>] [scale=<n>] [scale_end=<n>] [rot=<deg>] [align=tangent|upright] [warp=<n>] [seed=<n>] [flip_alt]`).
#[allow(clippy::too_many_arguments)]
fn emit_stamp_along(
    args: &[&str],
    base_state: &BrushState,
    space: GridSpace,
    line_no: usize,
    salt: &mut u64,
    strokes: &mut Vec<LayeredStroke>,
    directives: &mut Vec<LayerDirective>,
    bounds: &mut Option<GridBounds>,
    undo_steps: &mut usize,
    redo_steps: &mut usize,
    depth: usize,
) -> Result<()> {
    let spec = args.first().copied().ok_or_else(|| Error::Dsl {
        line: line_no,
        message: "stamp along requires stamp name(s) and at least two x,y points".to_string(),
    })?;

    let mut variants: Vec<(Vec<String>, f32)> = Vec::new();
    let mut weight_sum = 0.0_f32;
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (name, weight) = if let Some((n, w)) = part.split_once(':') {
            (n.trim(), parse_f32(w.trim(), line_no, "weight")?.max(0.01))
        } else {
            (part, 1.0_f32)
        };
        let body = base_state
            .stamps
            .get(name)
            .cloned()
            .ok_or_else(|| Error::Dsl {
                line: line_no,
                message: format!("unknown stamp '{name}'"),
            })?;
        weight_sum += weight;
        variants.push((body, weight));
    }
    if variants.is_empty() {
        return Err(Error::Dsl {
            line: line_no,
            message: "stamp along requires at least one valid stamp name".to_string(),
        });
    }

    let mut local = base_state.clone();
    let mut ctrl = Vec::new();
    let mut explicit_count: Option<usize> = None;
    let mut spacing: Option<f32> = None;
    let mut scale_start = 1.0_f32;
    let mut scale_end: Option<f32> = None;
    let mut rot_offset = 0.0_f32;
    let mut tangent_align = true;
    let mut flip_alt = false;
    let mut warp = 0.0_f32;
    let mut sp_jitter = 0.0_f32;
    let mut normal_jitter = 0.0_f32;
    let mut rot_jitter = 0.0_f32;
    let mut scale_jitter = 0.0_f32;
    let mut explicit_seed: Option<u64> = None;

    for &tok in &args[1..] {
        if let Some(val) = tok
            .strip_prefix("count=")
            .or_else(|| tok.strip_prefix("n="))
        {
            explicit_count = Some(val.parse::<usize>().map_err(|_| Error::Dsl {
                line: line_no,
                message: format!("invalid count '{val}'"),
            })?);
        } else if let Some(val) = tok
            .strip_prefix("spacing=")
            .or_else(|| tok.strip_prefix("sp="))
        {
            spacing = Some(parse_f32(val, line_no, "spacing")?.clamp(2.0, 400.0));
        } else if let Some(val) = tok
            .strip_prefix("sp_jitter=")
            .or_else(|| tok.strip_prefix("jitter_sp="))
        {
            sp_jitter = parse_f32(val, line_no, "sp_jitter")?.clamp(0.0, 0.95);
        } else if let Some(val) = tok
            .strip_prefix("normal_jitter=")
            .or_else(|| tok.strip_prefix("nj="))
        {
            normal_jitter = parse_f32(val, line_no, "normal_jitter")?.clamp(0.0, 120.0);
        } else if let Some(val) = tok
            .strip_prefix("rot_jitter=")
            .or_else(|| tok.strip_prefix("rj="))
        {
            rot_jitter = parse_f32(val, line_no, "rot_jitter")?.clamp(0.0, 180.0);
        } else if let Some(val) = tok
            .strip_prefix("scale_jitter=")
            .or_else(|| tok.strip_prefix("sj="))
        {
            scale_jitter = parse_f32(val, line_no, "scale_jitter")?.clamp(0.0, 0.85);
        } else if let Some(val) = tok
            .strip_prefix("scale=")
            .or_else(|| tok.strip_prefix("sc="))
        {
            scale_start = parse_f32(val, line_no, "scale")?.clamp(0.05, 20.0);
        } else if let Some(val) = tok.strip_prefix("scale_end=") {
            scale_end = Some(parse_f32(val, line_no, "scale_end")?.clamp(0.05, 20.0));
        } else if let Some(val) = tok.strip_prefix("rot=").or_else(|| tok.strip_prefix("a=")) {
            rot_offset = parse_f32(val, line_no, "rot")?;
        } else if let Some(val) = tok.strip_prefix("align=") {
            match val.to_ascii_lowercase().as_str() {
                "tangent" => tangent_align = true,
                "upright" | "none" => tangent_align = false,
                _ => {
                    return Err(Error::Dsl {
                        line: line_no,
                        message: format!("invalid align '{val}' (expected tangent|upright)"),
                    });
                }
            }
        } else if tok.eq_ignore_ascii_case("flip_alt") {
            flip_alt = true;
        } else if let Some(val) = tok
            .strip_prefix("warp=")
            .or_else(|| tok.strip_prefix("jitter="))
            .or_else(|| tok.strip_prefix("j="))
        {
            warp = parse_f32(val, line_no, "warp")?.clamp(0.0, 40.0);
        } else if let Some(val) = tok.strip_prefix("seed=") {
            explicit_seed = Some(val.parse::<u64>().map_err(|_| Error::Dsl {
                line: line_no,
                message: format!("invalid seed '{val}'"),
            })?);
        } else if let Some(p) = try_parse_point(tok) {
            ctrl.push(p);
        } else {
            apply_brush_tokens(&[tok], &mut local, line_no)?;
        }
    }

    if ctrl.len() < 2 {
        return Err(Error::Dsl {
            line: line_no,
            message: "stamp along requires at least two x,y spline points".to_string(),
        });
    }

    let dense = sample_guide_uniform(&ctrl, 96)?;
    let path_len: f32 = dense
        .windows(2)
        .map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1))
        .sum();
    let count = explicit_count
        .unwrap_or_else(|| {
            let sp = spacing.unwrap_or(28.0);
            ((path_len / sp).round() as usize + 1).clamp(2, 120)
        })
        .clamp(2, 160);

    let end_s = scale_end.unwrap_or(scale_start);
    let mut rng = SeededRng::new(explicit_seed.unwrap_or_else(|| next_salt(salt)));
    let step_u = 1.0 / (count - 1).max(1) as f32;

    for i in 0..count {
        let base_u = i as f32 * step_u;
        let jitter_u = if sp_jitter > 0.0 && i > 0 && i + 1 < count {
            (rng.next_f32() * 2.0 - 1.0) * 0.45 * sp_jitter * step_u
        } else {
            0.0
        };
        let u = (base_u + jitter_u).clamp(0.0, 1.0);
        let (px, py, tx_dir, ty_dir) = sample_point_and_tangent(&dense, u);
        let (nx, ny) = (-ty_dir, tx_dir);
        let n_off = if normal_jitter > 0.0 {
            (rng.next_f32() * 2.0 - 1.0) * normal_jitter
        } else {
            0.0
        };
        let tx = px + nx * n_off;
        let ty = py + ny * n_off;

        let base_sc = scale_start + (end_s - scale_start) * u;
        let sc = if scale_jitter > 0.0 {
            (base_sc * (1.0 + (rng.next_f32() * 2.0 - 1.0) * scale_jitter)).clamp(0.05, 20.0)
        } else {
            base_sc
        };
        let r_jit = if rot_jitter > 0.0 {
            (rng.next_f32() * 2.0 - 1.0) * rot_jitter
        } else {
            0.0
        };
        let angle = if tangent_align {
            ty_dir.atan2(tx_dir).to_degrees() + rot_offset + r_jit
        } else {
            rot_offset + r_jit
        };
        let mut pick = rng.next_f32() * weight_sum;
        let mut chosen = &variants[0].0;
        for (body, w) in &variants {
            pick -= *w;
            if pick <= 0.0 {
                chosen = body;
                break;
            }
        }
        let inst_seed = rng.next_u64();
        expand_and_emit_stamp(
            chosen,
            local.clone(),
            tx,
            ty,
            sc,
            sc,
            angle,
            flip_alt && i % 2 == 1,
            false,
            warp,
            inst_seed,
            space,
            salt,
            strokes,
            directives,
            bounds,
            undo_steps,
            redo_steps,
            depth,
        )?;
    }
    Ok(())
}

/// Evaluates position and unit tangent at normalized arc-length `u` in `0..=1` along a uniformly
/// sampled curve.
fn sample_point_and_tangent(dense: &[(f32, f32)], u: f32) -> (f32, f32, f32, f32) {
    let last = dense.len().saturating_sub(1);
    if last == 0 {
        return (dense[0].0, dense[0].1, 1.0, 0.0);
    }
    let f = u.clamp(0.0, 1.0) * last as f32;
    let idx = (f.floor() as usize).min(last - 1);
    let frac = f - idx as f32;
    let a = dense[idx];
    let b = dense[idx + 1];
    let px = a.0 + (b.0 - a.0) * frac;
    let py = a.1 + (b.1 - a.1) * frac;
    let prev = dense[idx.saturating_sub(1)];
    let next = dense[(idx + 2).min(last)];
    let dx = next.0 - prev.0;
    let dy = next.1 - prev.1;
    let len = dx.hypot(dy);
    if len > 1e-5 {
        (px, py, dx / len, dy / len)
    } else {
        (px, py, 1.0, 0.0)
    }
}

/// Native seeded woodblock grain texture (`grain [overrides] x1,y1 x2,y2 | poly x1,y1 ... [#c2] [angle=<deg>] [density=<0..1>] [len=<min:max>] [tone=<0..1>] [seed=<n>]`).
fn emit_grain_texture(
    args: &[&str],
    base_state: &BrushState,
    space: GridSpace,
    line_no: usize,
    salt: &mut u64,
    out: &mut Vec<LayeredStroke>,
    bounds: &mut Option<GridBounds>,
) -> Result<()> {
    let mut local = base_state.clone();
    local.tool = BrushTool::Pencil;
    let mut is_poly = false;
    let mut pts = Vec::new();
    let mut colors = Vec::new();
    let mut angle_deg = 0.0_f32;
    let mut density = 0.5_f32;
    let mut len_min = 36.0_f32;
    let mut len_max = 135.0_f32;
    let mut tone = 0.35_f32;
    let mut explicit_seed: Option<u64> = None;

    for &tok in args {
        if tok.eq_ignore_ascii_case("poly") {
            is_poly = true;
        } else if let Some(val) = tok
            .strip_prefix("angle=")
            .or_else(|| tok.strip_prefix("a="))
        {
            angle_deg = parse_f32(val, line_no, "angle")?;
        } else if let Some(val) = tok
            .strip_prefix("density=")
            .or_else(|| tok.strip_prefix("d="))
        {
            density = parse_f32(val, line_no, "density")?.clamp(0.05, 1.0);
        } else if let Some(val) = tok.strip_prefix("len=") {
            if let Some((a, b)) = val.split_once(':') {
                let lo = parse_f32(a, line_no, "len")?.clamp(4.0, 500.0);
                let hi = parse_f32(b, line_no, "len")?.clamp(4.0, 600.0);
                len_min = lo.min(hi);
                len_max = lo.max(hi).max(len_min + 2.0);
            } else {
                let v = parse_f32(val, line_no, "len")?.clamp(4.0, 500.0);
                len_min = (v * 0.55).max(4.0);
                len_max = (v * 1.45).max(len_min + 2.0);
            }
        } else if let Some(val) = tok.strip_prefix("tone=") {
            tone = parse_f32(val, line_no, "tone")?.clamp(0.0, 1.0);
        } else if let Some(val) = tok.strip_prefix("seed=") {
            explicit_seed = Some(val.parse::<u64>().map_err(|_| Error::Dsl {
                line: line_no,
                message: format!("invalid seed '{val}'"),
            })?);
        } else if let Some(p) = try_parse_point(tok) {
            pts.push(p);
        } else if tok.starts_with('#') {
            colors.push(parse_hex_color(tok, line_no)?);
        } else {
            apply_brush_tokens(&[tok], &mut local, line_no)?;
        }
    }

    let verts: Vec<(f32, f32)> = if is_poly {
        if pts.len() < 3 {
            return Err(Error::Dsl {
                line: line_no,
                message: "grain poly requires at least 3 x,y vertices".to_string(),
            });
        }
        pts
    } else {
        if pts.len() < 2 {
            return Err(Error::Dsl {
                line: line_no,
                message: "grain requires two corner points x1,y1 x2,y2 (or 'poly' + 3+ vertices)"
                    .to_string(),
            });
        }
        let (x0, x1) = (pts[0].0.min(pts[1].0), pts[0].0.max(pts[1].0));
        let (y0, y1) = (pts[0].1.min(pts[1].1), pts[0].1.max(pts[1].1));
        vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
    };

    let c1 = colors
        .first()
        .copied()
        .map(color_to_rgb)
        .unwrap_or_else(|| color_to_rgb(local.color));
    let c2 = colors.get(1).copied().map(color_to_rgb);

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

    let step = (local.width * (3.2 - 2.3 * density)).clamp(2.5, 44.0);
    let rows = ((span_y / step).ceil() as usize + 1).clamp(2, 200);
    let mut rng = SeededRng::new(explicit_seed.unwrap_or_else(|| next_salt(salt)));
    let phase = rng.next_f32() * 2.0 * PI;
    let to_orig = |rx: f32, ry: f32| (rx * cos_a - ry * sin_a, rx * sin_a + ry * cos_a);

    for i in 0..rows {
        let t = i as f32 / (rows - 1).max(1) as f32;
        let scan_y = min_ry + span_y * t + (rng.next_f32() - 0.5) * step * 0.45;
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
            if rx1 - rx0 < 3.0 {
                continue;
            }
            let mut cursor = rx0 + rng.next_f32() * len_min * 0.65;
            while cursor < rx1 - 3.0 {
                let seg_len = len_min + rng.next_f32() * (len_max - len_min);
                let seg_end = (cursor + seg_len).min(rx1);
                if seg_end - cursor >= 3.0 {
                    let mid = 0.5 * (cursor + seg_end);
                    let wave = (mid * 0.012 + scan_y * 0.03 + phase).sin() * step * 0.35
                        + (rng.next_f32() - 0.5) * step * 0.25;
                    let stroke_pts = vec![
                        to_orig(cursor, scan_y),
                        to_orig(mid, scan_y + wave),
                        to_orig(seg_end, scan_y + (rng.next_f32() - 0.5) * step * 0.2),
                    ];
                    let mut st = local.clone();
                    let tone_shift = (rng.next_f32() * 2.0 - 1.0) * tone * 44.0;
                    st.color = match c2 {
                        Some(other) => mix_color(c1, other, rng.next_f32(), tone_shift * 0.4),
                        None => mix_color(c1, c1, 0.0, tone_shift),
                    };
                    st.width = (local.width * (0.72 + rng.next_f32() * 0.56)).clamp(0.8, 40.0);
                    st.pressure =
                        (local.pressure * (0.55 + rng.next_f32() * 0.45)).clamp(0.12, 1.0);
                    emit_grid_strokes(&stroke_pts, true, &st, space, false, salt, out, bounds)?;
                }
                let gap = (len_min * (0.35 + (1.0 - density) * 1.4)) * (0.5 + rng.next_f32());
                cursor = seg_end + gap.max(4.0);
            }
        }
    }
    Ok(())
}

/// Compound boolean silhouette union (`union [overrides] [#c1] [#c2] [angle=<deg>] [outline=#hex] [ow=<n>] [res=<n>] [fill=off] ... end`).
///
/// Merges additive shapes (`blob`, `poly`, `oval`, `rect`, `stamp`, `stamp along`) and subtractive
/// cavities (`sub`/`cut` variants) into a single seamless silhouette before emitting unified fill
/// sweeps and crisp outer/hole ink outlines with zero internal seams.
#[allow(clippy::too_many_arguments)]
fn emit_union_block(
    header_args: &[&str],
    body: &[String],
    base_state: &BrushState,
    space: GridSpace,
    line_no: usize,
    salt: &mut u64,
    out: &mut Vec<LayeredStroke>,
    bounds: &mut Option<GridBounds>,
) -> Result<()> {
    let mut local = base_state.clone();
    let mut colors = Vec::new();
    let mut angle_deg = 0.0_f32;
    let mut outline_color: Option<InkColor> = None;
    let mut outline_width: Option<f32> = None;
    let mut res = 1.5_f32;
    let mut emit_fill = true;

    for &tok in header_args {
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
            outline_width = Some(parse_f32(val, line_no, "ow")?.clamp(0.8, 40.0));
        } else if let Some(val) = tok.strip_prefix("res=") {
            res = parse_f32(val, line_no, "res")?.clamp(0.6, 8.0);
        } else if tok.eq_ignore_ascii_case("fill=off") || tok.eq_ignore_ascii_case("nofill") {
            emit_fill = false;
        } else if tok.starts_with('#') {
            colors.push(parse_hex_color(tok, line_no)?);
        } else {
            apply_brush_tokens(&[tok], &mut local, line_no)?;
        }
    }

    let mut shapes = Vec::new();
    collect_union_shapes(body, base_state, line_no, salt, &mut shapes, 0)?;
    if !shapes.iter().any(|s| s.additive) {
        return Err(Error::Dsl {
            line: line_no,
            message: "union block requires at least one additive shape (blob|poly|oval|rect|stamp)"
                .to_string(),
        });
    }

    let brush_w = local.width.max(3.5);
    let fill_step = (brush_w * 0.44).max(2.0);
    let Some(result) = compute_union(&shapes, angle_deg, fill_step, res) else {
        return Ok(());
    };

    let c1 = colors
        .first()
        .copied()
        .map(color_to_rgb)
        .unwrap_or_else(|| color_to_rgb(local.color));
    let c2 = colors.get(1).copied().map(color_to_rgb).unwrap_or(c1);
    let mut rng = SeededRng::new(next_salt(salt));

    if emit_fill {
        for (a, b, t) in result.fill_sweeps {
            let mid = (
                0.5 * (a.0 + b.0),
                0.5 * (a.1 + b.1) + (rng.next_f32() - 0.5) * brush_w * 0.04,
            );
            let mut st = local.clone();
            st.color = mix_color(c1, c2, t, (rng.next_f32() - 0.5) * 4.0);
            st.width = brush_w * (0.95 + rng.next_f32() * 0.10);
            emit_grid_strokes(&[a, mid, b], true, &st, space, true, salt, out, bounds)?;
        }
    }

    if let Some(oc) = outline_color {
        let mut ink = local.clone();
        ink.tool = BrushTool::Calligraphy;
        ink.color = oc;
        ink.width = outline_width.unwrap_or(3.6);
        ink.pressure = 0.94;
        ink.taper = 0.78;
        for contour in result.contours {
            emit_grid_strokes(&contour, false, &ink, space, true, salt, out, bounds)?;
        }
    } else if emit_fill {
        let mut rim = local.clone();
        rim.color = mix_color(c1, c2, 0.5, 0.0);
        rim.width = (brush_w * 0.65).max(2.2);
        for contour in result.contours {
            emit_grid_strokes(&contour, false, &rim, space, true, salt, out, bounds)?;
        }
    }
    Ok(())
}

fn collect_union_shapes(
    body: &[String],
    base_state: &BrushState,
    line_no: usize,
    salt: &mut u64,
    shapes: &mut Vec<UnionShape>,
    depth: usize,
) -> Result<()> {
    if depth > 4 {
        return Err(Error::Dsl {
            line: line_no,
            message: "union stamp expansion depth exceeded limit (max 4)".to_string(),
        });
    }
    for stmt in body {
        let tokens: Vec<&str> = stmt.split_whitespace().collect();
        if tokens.is_empty() {
            continue;
        }
        let mut idx = 0usize;
        let mut additive = true;
        if tokens[0].eq_ignore_ascii_case("sub") || tokens[0].eq_ignore_ascii_case("cut") {
            additive = false;
            idx = 1;
        }
        let Some(&kind_raw) = tokens.get(idx) else {
            return Err(Error::Dsl {
                line: line_no,
                message: "union sub/cut requires a shape command (blob|poly|oval|rect)".to_string(),
            });
        };
        let kind = kind_raw.to_ascii_lowercase();
        let args = &tokens[idx + 1..];
        match kind.as_str() {
            "blob" | "shape" => {
                let pts: Vec<(f32, f32)> = args.iter().filter_map(|t| try_parse_point(t)).collect();
                if pts.len() < 3 {
                    return Err(Error::Dsl {
                        line: line_no,
                        message: "union blob requires at least 3 x,y points".to_string(),
                    });
                }
                let v2: Vec<Vec2> = pts.iter().map(|&(x, y)| Vec2::new(x, y)).collect();
                let smooth: Vec<(f32, f32)> = sample_catmull_rom(&v2, true, 0.5, 5.0)?
                    .into_iter()
                    .map(|p| (p.x, p.y))
                    .collect();
                shapes.push(UnionShape {
                    additive,
                    verts: smooth,
                });
            }
            "poly" | "fill" => {
                let pts: Vec<(f32, f32)> = args.iter().filter_map(|t| try_parse_point(t)).collect();
                if pts.len() < 3 {
                    return Err(Error::Dsl {
                        line: line_no,
                        message: "union poly requires at least 3 x,y points".to_string(),
                    });
                }
                shapes.push(UnionShape {
                    additive,
                    verts: pts,
                });
            }
            "rect" => {
                let pts: Vec<(f32, f32)> = args.iter().filter_map(|t| try_parse_point(t)).collect();
                if pts.len() < 2 {
                    return Err(Error::Dsl {
                        line: line_no,
                        message: "union rect requires x1,y1 x2,y2".to_string(),
                    });
                }
                let (x0, x1) = (pts[0].0.min(pts[1].0), pts[0].0.max(pts[1].0));
                let (y0, y1) = (pts[0].1.min(pts[1].1), pts[0].1.max(pts[1].1));
                shapes.push(UnionShape {
                    additive,
                    verts: vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)],
                });
            }
            "oval" | "sfumato" => {
                let mut pts = Vec::new();
                let mut rot_deg = 0.0_f32;
                for &tok in args {
                    if let Some(val) = tok.strip_prefix("rot=").or_else(|| tok.strip_prefix("a=")) {
                        rot_deg = parse_f32(val, line_no, "rot")?;
                    } else if let Some(p) = try_parse_point(tok) {
                        pts.push(p);
                    }
                }
                if pts.len() < 2 {
                    return Err(Error::Dsl {
                        line: line_no,
                        message: "union oval requires cx,cy rx,ry".to_string(),
                    });
                }
                shapes.push(UnionShape {
                    additive,
                    verts: sample_oval_polygon(pts[0], pts[1].0.abs(), pts[1].1.abs(), rot_deg, 32),
                });
            }
            "stamp" => {
                if args.is_empty() {
                    return Err(Error::Dsl {
                        line: line_no,
                        message: "union stamp requires a stamp name or 'along'".to_string(),
                    });
                }
                let expanded = if args[0].eq_ignore_ascii_case("along") {
                    expand_stamp_along_lines(&args[1..], base_state, line_no, salt)?
                } else {
                    expand_stamp_instance_lines(args, base_state, line_no, salt)?
                };
                if !additive {
                    let subbed: Vec<String> =
                        expanded.into_iter().map(|l| format!("sub {l}")).collect();
                    collect_union_shapes(&subbed, base_state, line_no, salt, shapes, depth + 1)?;
                } else {
                    collect_union_shapes(&expanded, base_state, line_no, salt, shapes, depth + 1)?;
                }
            }
            _ => {
                // Non-area commands inside a reused stamp body (such as detail dots or lines)
                // are skipped when extracting silhouette union polygons.
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn transform_stamp_body_lines(
    body: &[String],
    tx: f32,
    ty: f32,
    sx: f32,
    sy: f32,
    rot_deg: f32,
    flip_x: bool,
    flip_y: bool,
    warp: f32,
    seed: u64,
) -> Vec<String> {
    let fx = if flip_x { -sx } else { sx };
    let fy = if flip_y { -sy } else { sy };
    let avg_scale = 0.5 * (sx.abs() + sy.abs());
    let rad = rot_deg.to_radians();
    let (cos_a, sin_a) = (rad.cos(), rad.sin());
    let mut out = Vec::with_capacity(body.len());
    for stmt in body {
        let mut toks = Vec::new();
        for tok in stmt.split_whitespace() {
            if let Some((lx, ly)) = try_parse_point(tok) {
                let (wx, wy) = coherent_warp(lx, ly, seed, warp);
                let px = (lx + wx) * fx;
                let py = (ly + wy) * fy;
                let rx = px * cos_a - py * sin_a;
                let ry = px * sin_a + py * cos_a;
                toks.push(format!("{:.2},{:.2}", tx + rx, ty + ry));
            } else if let Some(val) = tok.strip_prefix("w=")
                && let Ok(w) = val.parse::<f32>()
            {
                toks.push(format!("w={:.2}", (w * avg_scale).clamp(0.5, 300.0)));
            } else {
                toks.push(tok.to_string());
            }
        }
        out.push(toks.join(" "));
    }
    out
}

fn expand_stamp_instance_lines(
    args: &[&str],
    base_state: &BrushState,
    line_no: usize,
    salt: &mut u64,
) -> Result<Vec<String>> {
    let name = args[0];
    let body = base_state.stamps.get(name).ok_or_else(|| Error::Dsl {
        line: line_no,
        message: format!("unknown stamp '{name}'"),
    })?;
    let mut origin = None;
    let mut sx = 1.0_f32;
    let mut sy = 1.0_f32;
    let mut rot_deg = 0.0_f32;
    let mut flip_x = false;
    let mut flip_y = false;
    let mut warp = 0.0_f32;
    let mut explicit_seed = None;
    for &tok in &args[1..] {
        if let Some(val) = tok
            .strip_prefix("scale=")
            .or_else(|| tok.strip_prefix("sc="))
        {
            let s = parse_f32(val, line_no, "scale")?.clamp(0.05, 20.0);
            sx = s;
            sy = s;
        } else if let Some(val) = tok.strip_prefix("sx=") {
            sx = parse_f32(val, line_no, "sx")?.clamp(0.05, 20.0);
        } else if let Some(val) = tok.strip_prefix("sy=") {
            sy = parse_f32(val, line_no, "sy")?.clamp(0.05, 20.0);
        } else if let Some(val) = tok.strip_prefix("rot=").or_else(|| tok.strip_prefix("a=")) {
            rot_deg = parse_f32(val, line_no, "rot")?;
        } else if tok.eq_ignore_ascii_case("flipx") {
            flip_x = true;
        } else if tok.eq_ignore_ascii_case("flipy") {
            flip_y = true;
        } else if let Some(val) = tok
            .strip_prefix("warp=")
            .or_else(|| tok.strip_prefix("jitter="))
            .or_else(|| tok.strip_prefix("j="))
        {
            warp = parse_f32(val, line_no, "warp")?.clamp(0.0, 40.0);
        } else if let Some(val) = tok.strip_prefix("seed=") {
            explicit_seed = Some(val.parse::<u64>().map_err(|_| Error::Dsl {
                line: line_no,
                message: format!("invalid seed '{val}'"),
            })?);
        } else if let Some(p) = try_parse_point(tok) {
            origin = Some(p);
        }
    }
    let (tx, ty) = origin.ok_or_else(|| Error::Dsl {
        line: line_no,
        message: format!("union stamp '{name}' requires x,y placement"),
    })?;
    let seed = explicit_seed.unwrap_or_else(|| next_salt(salt));
    Ok(transform_stamp_body_lines(
        body, tx, ty, sx, sy, rot_deg, flip_x, flip_y, warp, seed,
    ))
}

fn expand_stamp_along_lines(
    args: &[&str],
    base_state: &BrushState,
    line_no: usize,
    salt: &mut u64,
) -> Result<Vec<String>> {
    let spec = args.first().copied().ok_or_else(|| Error::Dsl {
        line: line_no,
        message: "union stamp along requires stamp name(s) and points".to_string(),
    })?;
    let mut variants: Vec<(&[String], f32)> = Vec::new();
    let mut weight_sum = 0.0_f32;
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (name, weight) = if let Some((n, w)) = part.split_once(':') {
            (n.trim(), parse_f32(w.trim(), line_no, "weight")?.max(0.01))
        } else {
            (part, 1.0_f32)
        };
        let body = base_state
            .stamps
            .get(name)
            .map(Vec::as_slice)
            .ok_or_else(|| Error::Dsl {
                line: line_no,
                message: format!("unknown stamp '{name}'"),
            })?;
        weight_sum += weight;
        variants.push((body, weight));
    }
    let mut ctrl = Vec::new();
    let mut explicit_count = None;
    let mut spacing = None;
    let mut scale_start = 1.0_f32;
    let mut scale_end = None;
    let mut rot_offset = 0.0_f32;
    let mut tangent_align = true;
    let mut flip_alt = false;
    let mut warp = 0.0_f32;
    let mut sp_jitter = 0.0_f32;
    let mut normal_jitter = 0.0_f32;
    let mut rot_jitter = 0.0_f32;
    let mut scale_jitter = 0.0_f32;
    let mut explicit_seed = None;

    for &tok in &args[1..] {
        if let Some(val) = tok
            .strip_prefix("count=")
            .or_else(|| tok.strip_prefix("n="))
        {
            explicit_count = Some(val.parse::<usize>().map_err(|_| Error::Dsl {
                line: line_no,
                message: format!("invalid count '{val}'"),
            })?);
        } else if let Some(val) = tok
            .strip_prefix("spacing=")
            .or_else(|| tok.strip_prefix("sp="))
        {
            spacing = Some(parse_f32(val, line_no, "spacing")?.clamp(2.0, 400.0));
        } else if let Some(val) = tok
            .strip_prefix("sp_jitter=")
            .or_else(|| tok.strip_prefix("jitter_sp="))
        {
            sp_jitter = parse_f32(val, line_no, "sp_jitter")?.clamp(0.0, 0.95);
        } else if let Some(val) = tok
            .strip_prefix("normal_jitter=")
            .or_else(|| tok.strip_prefix("nj="))
        {
            normal_jitter = parse_f32(val, line_no, "normal_jitter")?.clamp(0.0, 120.0);
        } else if let Some(val) = tok
            .strip_prefix("rot_jitter=")
            .or_else(|| tok.strip_prefix("rj="))
        {
            rot_jitter = parse_f32(val, line_no, "rot_jitter")?.clamp(0.0, 180.0);
        } else if let Some(val) = tok
            .strip_prefix("scale_jitter=")
            .or_else(|| tok.strip_prefix("sj="))
        {
            scale_jitter = parse_f32(val, line_no, "scale_jitter")?.clamp(0.0, 0.85);
        } else if let Some(val) = tok
            .strip_prefix("scale=")
            .or_else(|| tok.strip_prefix("sc="))
        {
            scale_start = parse_f32(val, line_no, "scale")?.clamp(0.05, 20.0);
        } else if let Some(val) = tok.strip_prefix("scale_end=") {
            scale_end = Some(parse_f32(val, line_no, "scale_end")?.clamp(0.05, 20.0));
        } else if let Some(val) = tok.strip_prefix("rot=").or_else(|| tok.strip_prefix("a=")) {
            rot_offset = parse_f32(val, line_no, "rot")?;
        } else if let Some(val) = tok.strip_prefix("align=") {
            tangent_align = !matches!(val.to_ascii_lowercase().as_str(), "upright" | "none");
        } else if tok.eq_ignore_ascii_case("flip_alt") {
            flip_alt = true;
        } else if let Some(val) = tok
            .strip_prefix("warp=")
            .or_else(|| tok.strip_prefix("jitter="))
            .or_else(|| tok.strip_prefix("j="))
        {
            warp = parse_f32(val, line_no, "warp")?.clamp(0.0, 40.0);
        } else if let Some(val) = tok.strip_prefix("seed=") {
            explicit_seed = Some(val.parse::<u64>().map_err(|_| Error::Dsl {
                line: line_no,
                message: format!("invalid seed '{val}'"),
            })?);
        } else if let Some(p) = try_parse_point(tok) {
            ctrl.push(p);
        }
    }
    if ctrl.len() < 2 {
        return Err(Error::Dsl {
            line: line_no,
            message: "union stamp along requires at least two x,y spline points".to_string(),
        });
    }
    let dense = sample_guide_uniform(&ctrl, 96)?;
    let path_len: f32 = dense
        .windows(2)
        .map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1))
        .sum();
    let count = explicit_count
        .unwrap_or_else(|| {
            ((path_len / spacing.unwrap_or(28.0)).round() as usize + 1).clamp(2, 120)
        })
        .clamp(2, 160);
    let end_s = scale_end.unwrap_or(scale_start);
    let mut rng = SeededRng::new(explicit_seed.unwrap_or_else(|| next_salt(salt)));
    let step_u = 1.0 / (count - 1).max(1) as f32;
    let mut out = Vec::new();
    for i in 0..count {
        let base_u = i as f32 * step_u;
        let jitter_u = if sp_jitter > 0.0 && i > 0 && i + 1 < count {
            (rng.next_f32() * 2.0 - 1.0) * 0.45 * sp_jitter * step_u
        } else {
            0.0
        };
        let u = (base_u + jitter_u).clamp(0.0, 1.0);
        let (px, py, tx_dir, ty_dir) = sample_point_and_tangent(&dense, u);
        let (nx, ny) = (-ty_dir, tx_dir);
        let n_off = if normal_jitter > 0.0 {
            (rng.next_f32() * 2.0 - 1.0) * normal_jitter
        } else {
            0.0
        };
        let base_sc = scale_start + (end_s - scale_start) * u;
        let sc = if scale_jitter > 0.0 {
            (base_sc * (1.0 + (rng.next_f32() * 2.0 - 1.0) * scale_jitter)).clamp(0.05, 20.0)
        } else {
            base_sc
        };
        let r_jit = if rot_jitter > 0.0 {
            (rng.next_f32() * 2.0 - 1.0) * rot_jitter
        } else {
            0.0
        };
        let angle = if tangent_align {
            ty_dir.atan2(tx_dir).to_degrees() + rot_offset + r_jit
        } else {
            rot_offset + r_jit
        };
        let mut pick = rng.next_f32() * weight_sum;
        let mut chosen = variants[0].0;
        for &(body, w) in &variants {
            pick -= w;
            if pick <= 0.0 {
                chosen = body;
                break;
            }
        }
        let inst_seed = rng.next_u64();
        out.extend(transform_stamp_body_lines(
            chosen,
            px + nx * n_off,
            py + ny * n_off,
            sc,
            sc,
            angle,
            flip_alt && i % 2 == 1,
            false,
            warp,
            inst_seed,
        ));
    }
    Ok(out)
}

/// Places a previously defined compound stamp with affine transform and coherent warp
/// (`stamp <name> x,y [scale=<n>] [sx=<n>] [sy=<n>] [rot=<deg>] [flipx] [flipy] [warp=<n>|jitter=<n>] [seed=<n>] [overrides]`).
#[allow(clippy::too_many_arguments)]
fn emit_stamp_instance(
    args: &[&str],
    base_state: &BrushState,
    space: GridSpace,
    line_no: usize,
    salt: &mut u64,
    strokes: &mut Vec<LayeredStroke>,
    directives: &mut Vec<LayerDirective>,
    bounds: &mut Option<GridBounds>,
    undo_steps: &mut usize,
    redo_steps: &mut usize,
    depth: usize,
) -> Result<()> {
    let name = args[0];
    let body = base_state
        .stamps
        .get(name)
        .cloned()
        .ok_or_else(|| Error::Dsl {
            line: line_no,
            message: format!("unknown stamp '{name}'"),
        })?;

    let mut local = base_state.clone();
    let mut origin: Option<(f32, f32)> = None;
    let mut sx = 1.0_f32;
    let mut sy = 1.0_f32;
    let mut rot_deg = 0.0_f32;
    let mut flip_x = false;
    let mut flip_y = false;
    let mut warp = 0.0_f32;
    let mut explicit_seed: Option<u64> = None;

    for &tok in &args[1..] {
        if let Some(val) = tok
            .strip_prefix("scale=")
            .or_else(|| tok.strip_prefix("sc="))
        {
            let s = parse_f32(val, line_no, "scale")?.clamp(0.05, 20.0);
            sx = s;
            sy = s;
        } else if let Some(val) = tok.strip_prefix("sx=") {
            sx = parse_f32(val, line_no, "sx")?.clamp(0.05, 20.0);
        } else if let Some(val) = tok.strip_prefix("sy=") {
            sy = parse_f32(val, line_no, "sy")?.clamp(0.05, 20.0);
        } else if let Some(val) = tok.strip_prefix("rot=").or_else(|| tok.strip_prefix("a=")) {
            rot_deg = parse_f32(val, line_no, "rot")?;
        } else if tok.eq_ignore_ascii_case("flipx") {
            flip_x = true;
        } else if tok.eq_ignore_ascii_case("flipy") {
            flip_y = true;
        } else if let Some(val) = tok
            .strip_prefix("warp=")
            .or_else(|| tok.strip_prefix("jitter="))
            .or_else(|| tok.strip_prefix("j="))
        {
            warp = parse_f32(val, line_no, "warp")?.clamp(0.0, 40.0);
        } else if let Some(val) = tok.strip_prefix("seed=") {
            explicit_seed = Some(val.parse::<u64>().map_err(|_| Error::Dsl {
                line: line_no,
                message: format!("invalid seed '{val}'"),
            })?);
        } else if let Some(p) = try_parse_point(tok) {
            origin = Some(p);
        } else {
            apply_brush_tokens(&[tok], &mut local, line_no)?;
        }
    }

    let (tx, ty) = origin.ok_or_else(|| Error::Dsl {
        line: line_no,
        message: format!("stamp '{name}' requires placement coordinate x,y"),
    })?;

    let seed = explicit_seed.unwrap_or_else(|| next_salt(salt));
    expand_and_emit_stamp(
        &body, local, tx, ty, sx, sy, rot_deg, flip_x, flip_y, warp, seed, space, salt, strokes,
        directives, bounds, undo_steps, redo_steps, depth,
    )
}
